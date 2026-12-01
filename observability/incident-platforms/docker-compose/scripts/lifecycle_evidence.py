"""Source-pinned read-only lifecycle decisions; no Docker or publication here."""

import hashlib
import json
from pathlib import Path
import subprocess

PROJECT = Path(__file__).resolve().parents[1]
SOURCE = PROJECT / "scripts/case-report"
BINARY = PROJECT / ".build/case-report/debug/incident-compose-case-report"
INPUTS = (
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "src/main.rs",
    "src/history.rs",
    "src/live.rs",
    "src/custody.rs",
    "../resource-reducer/Cargo.toml",
    "../resource-reducer/src/lib.rs",
)


def digest(path):
    if path.resolve() != path or not path.is_file():
        raise RuntimeError("Missing or linked lifecycle checker input: " + str(path))
    value = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(65536), b""):
            value.update(block)
    return value.hexdigest()


def identity():
    paths = [SOURCE / name for name in INPUTS[:7]] + [
        PROJECT / "scripts/resource-reducer" / name
        for name in ("Cargo.toml", "src/lib.rs")
    ]
    return hashlib.sha256(
        "".join(digest(path) for path in paths).encode()
    ).hexdigest(), digest(BINARY)


class Checker:
    def __init__(self, root):
        self.root = Path(root)
        if self.root.resolve() != self.root:
            raise RuntimeError("Lifecycle evidence requires the physical example root")
        self.pin = identity()
        compiled = subprocess.check_output(
            [BINARY, "--source-sha256"], env={}, text=True, timeout=15
        ).strip()
        if compiled != self.pin[0] or identity() != self.pin:
            raise RuntimeError("Stale lifecycle checker; run make build-case-report")

    def check(self, mode, **fields):
        if identity() != self.pin:
            raise RuntimeError("Lifecycle checker changed during operation")
        result = subprocess.run(
            [BINARY, "--custody"],
            cwd=self.root,
            input=json.dumps(dict(mode=mode, **fields), allow_nan=False),
            text=True,
            capture_output=True,
            env={},
            timeout=120,
        )
        if result.returncode:
            raise RuntimeError(result.stderr.strip() or "Lifecycle custody refused")
        if identity() != self.pin:
            raise RuntimeError("Lifecycle checker changed during operation")
        return json.loads(result.stdout)
