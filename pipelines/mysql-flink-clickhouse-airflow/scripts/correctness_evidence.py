"""Call the source-bound local C++ oracle; all native transport stays in Python."""

import json
from pathlib import Path
import subprocess

from curate import BINARY, native_identity

SOURCE = Path(__file__).absolute()
PROJECT = SOURCE.parents[1]


def source_paths():
    paths = [
        SOURCE,
        *[
            PROJECT / "scripts" / name
            for name in ("control.py", "correctness.py", "curate.py", "lab.py")
        ],
    ]
    if any(path.resolve() != path or not path.is_file() for path in paths):
        raise RuntimeError("Correctness entrypoints must be unlinked checkout files")
    if BINARY != PROJECT / ".build/report-evidence/cdc-report-evidence":
        raise RuntimeError("Correctness oracle belongs to another checkout")


class CorrectnessEvidence:
    def __init__(self, root):
        source_paths()
        self.root = Path(root)
        if self.root.resolve() != self.root:
            raise RuntimeError(
                "Correctness evidence requires the physical example root"
            )
        try:
            self.pin = native_identity()
        except FileNotFoundError as error:
            raise RuntimeError(
                "Run make build-report-evidence before correctness checks"
            ) from error
        compiled = subprocess.check_output(
            [BINARY, "--source-sha256"], text=True, timeout=15, env={}
        ).strip()
        if compiled != self.pin[0] or native_identity() != self.pin:
            raise RuntimeError(
                "Stale correctness oracle; run make build-report-evidence"
            )

    def check(self, mode, **fields):
        if native_identity() != self.pin:
            raise RuntimeError("Correctness oracle changed during verification")
        result = subprocess.run(
            [BINARY, self.root, "--correctness"],
            input=json.dumps(dict(mode=mode, **fields), allow_nan=False),
            capture_output=True,
            text=True,
            env={},
            timeout=120,
        )
        if result.returncode:
            raise RuntimeError(
                result.stderr.strip() or "Native correctness evidence refused"
            )
        if native_identity() != self.pin:
            raise RuntimeError("Correctness oracle changed during verification")
        return json.loads(result.stdout)
