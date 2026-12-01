"""Source-bound host traffic reporting; no server transport or publication."""

import hashlib
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).absolute().parents[1]
BINARY = ROOT / ".build/traffic-evidence/vespa-traffic-evidence"
INPUTS = ("CMakeLists.txt", "main.cpp")
_checker = None


def digest(path):
    if not path.is_file() or path.resolve() != path:
        raise ValueError("Expected regular unlinked traffic tooling: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    source = "".join(digest(ROOT / "traffic-evidence" / name) for name in INPUTS)
    return hashlib.sha256(source.encode("ascii")).hexdigest(), digest(BINARY)


class TrafficEvidence:
    def __init__(self):
        try:
            self.pin = identity()
        except OSError as error:
            raise ValueError(
                "Run make build-traffic-evidence before reporting"
            ) from error
        compiled = subprocess.check_output(
            [BINARY, "--source-sha256"], env={}, text=True, timeout=15
        ).strip()
        if compiled != self.pin[0] or identity() != self.pin:
            raise ValueError("Stale traffic checker; run make build-traffic-evidence")

    def summarize(self, directory):
        if identity() != self.pin:
            raise ValueError("Traffic checker changed before reduction")
        result = subprocess.run(
            [BINARY, str(Path(directory).absolute())],
            env={},
            text=True,
            capture_output=True,
            timeout=120,
        )
        if result.returncode:
            raise ValueError(result.stderr.strip() or "Native traffic reduction failed")
        if identity() != self.pin:
            raise ValueError("Traffic checker changed during reduction")
        return json.loads(result.stdout)


def checker():
    global _checker
    if _checker is None:
        _checker = TrafficEvidence()
    return _checker


def summarize(directory):
    return checker().summarize(directory)
