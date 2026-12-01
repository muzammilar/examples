"""Bind recovery decisions to the local native source and executable."""

import hashlib
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "job-evidence"
BINARY = ROOT / ".build/job-evidence/flink-job-evidence"
INPUTS = ("CMakeLists.txt", "main.cpp", "resources.cpp")


def digest(path):
    if not path.is_file() or path.resolve() != path:
        raise RuntimeError("Expected local unlinked Flink evidence tooling")
    return hashlib.sha256(path.read_bytes()).hexdigest()


def identity():
    contents = "".join(digest(SOURCE / name) for name in INPUTS)
    return hashlib.sha256(contents.encode("ascii")).hexdigest(), digest(BINARY)


class JobEvidence:
    def __init__(self):
        self.pin = identity()
        compiled = subprocess.check_output(
            [BINARY, "--source-sha256"], text=True, timeout=15, env={}
        ).strip()
        if compiled != self.pin[0] or identity() != self.pin:
            raise RuntimeError(
                "Run make build-job-evidence to refresh the native checker"
            )

    def check(self, mode, **request):
        if identity() != self.pin:
            raise RuntimeError("Flink evidence tooling changed before validation")
        result = subprocess.run(
            [BINARY, mode],
            input=json.dumps(request, allow_nan=False),
            text=True,
            capture_output=True,
            timeout=30,
            env={},
        )
        if result.returncode:
            raise ValueError(
                result.stderr.strip() or "Flink recovery evidence rejected"
            )
        if identity() != self.pin:
            raise RuntimeError("Flink evidence tooling changed during validation")
        return json.loads(result.stdout)
