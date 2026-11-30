"""Source-bound pure evidence checker; no cluster access or publication."""

import hashlib
import json
from pathlib import Path
import subprocess

SOURCES = (
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "src/main.rs",
    "src/resources.rs",
    "src/evidence.rs",
    "src/phases.rs",
    "src/bootstrap.rs",
)


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in (path, *path.parents)):
        raise RuntimeError("Expected regular unlinked evidence tooling: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity(root):
    link = root / "report-tool"
    if not link.is_symlink() or link.readlink() != Path(
        "../deployment-tools/case-report"
    ):
        raise RuntimeError("Unexpected tracked case reporter link")
    source = root.parent / "deployment-tools/case-report"
    source_sha = hashlib.sha256(
        "".join(digest(source / name) for name in SOURCES).encode()
    ).hexdigest()
    binary = root / ".build/case-report/debug/incident-kubernetes-case-report"
    return binary, source_sha, digest(binary)


def preflight(root):
    before = identity(root)
    actual = subprocess.check_output(
        [str(before[0]), "--source-sha256"], text=True, timeout=15, env={}
    ).strip()
    if actual != before[1] or identity(root) != before:
        raise RuntimeError("Evidence checker is stale; run make build-evidence")
    return before


def check(root, mode, **request):
    before = preflight(root)
    response = subprocess.run(
        [str(before[0]), "--evidence"],
        cwd=root,
        text=True,
        input=json.dumps({"mode": mode, **request}),
        capture_output=True,
        timeout=120,
        env={},
    )
    if response.returncode:
        raise RuntimeError(
            response.stderr.strip() or "Native evidence validation failed"
        )
    if identity(root) != before:
        raise RuntimeError("Evidence checker changed during validation")
    return json.loads(response.stdout)
