"""Run the source-bound native CDC cut and body checks."""

import hashlib
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).absolute().parents[1]
SOURCE = ROOT / "correctness-evidence"
BINARY = ROOT / ".build/correctness-evidence/cdc-correctness-evidence"


def digest(path):
    if path.resolve() != path or not path.is_file():
        raise RuntimeError(f"Expected an unlinked CDC evidence input: {path}")
    return hashlib.sha256(path.read_bytes()).hexdigest()


def identity():
    sources = "".join(
        digest(SOURCE / name)
        for name in ("CMakeLists.txt", "main.cpp", "witness.cpp", "report.cpp")
    )
    return hashlib.sha256(sources.encode("ascii")).hexdigest(), digest(BINARY)


class CorrectnessEvidence:
    def __init__(self):
        self.pin = identity()
        compiled = subprocess.check_output(
            [BINARY, "--source-sha256"], text=True, env={}, timeout=10
        ).strip()
        if compiled != self.pin[0] or identity() != self.pin:
            raise RuntimeError(
                "Stale CDC evidence tool; run make build-correctness-evidence"
            )

    def check(self, mode, **request):
        if identity() != self.pin:
            raise RuntimeError("CDC evidence tool changed during verification")
        result = subprocess.run(
            [BINARY, mode],
            input=json.dumps(request, allow_nan=False),
            text=True,
            capture_output=True,
            env={},
            timeout=15,
        )
        if result.returncode:
            raise ValueError(result.stderr.strip() or "Native CDC evidence rejected")
        if identity() != self.pin:
            raise RuntimeError("CDC evidence tool changed during verification")
        return json.loads(result.stdout)
