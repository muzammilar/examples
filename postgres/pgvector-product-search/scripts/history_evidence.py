"""Source-bound host history observations; no PostgreSQL or Docker transport."""

import hashlib
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).absolute().parents[1]
SOURCE = ROOT / "history-evidence"
BINARY = ROOT / ".build/history-evidence/pgvector-history-evidence"
INPUTS = ("CMakeLists.txt", "main.cpp")
_checker = None


def digest(path):
    if not path.is_file() or path.resolve() != path:
        raise RuntimeError("Expected unlinked regular history tooling")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    sources = "".join(digest(SOURCE / name) for name in INPUTS)
    return hashlib.sha256(sources.encode("ascii")).hexdigest(), digest(BINARY)


class HistoryEvidence:
    def __init__(self, root=ROOT):
        self.root = Path(root).absolute()
        if self.root.resolve() != self.root:
            raise RuntimeError("Expected physical history root")
        try:
            self.pin = identity()
        except FileNotFoundError as error:
            raise RuntimeError(
                "Run make build-history-evidence before recovery"
            ) from error
        compiled = subprocess.check_output(
            [BINARY, "--source-sha256"], text=True, env={}, timeout=15
        ).strip()
        if compiled != self.pin[0] or identity() != self.pin:
            raise RuntimeError("Stale history checker; run make build-history-evidence")

    def check(self, mode, **request):
        if identity() != self.pin:
            raise RuntimeError("History checker changed before observation")
        result = subprocess.run(
            [BINARY, mode, self.root],
            input=json.dumps(request, allow_nan=False).encode("utf-8"),
            capture_output=True,
            env={},
            timeout=120,
        )
        if result.returncode:
            raise RuntimeError(
                result.stderr.decode("utf-8", errors="replace").strip()
                or "Native history observation failed"
            )
        if identity() != self.pin:
            raise RuntimeError("History checker changed during observation")
        return json.loads(result.stdout)


def checker():
    global _checker
    if _checker is None:
        _checker = HistoryEvidence()
    return _checker


def check(mode, **request):
    return checker().check(mode, **request)
