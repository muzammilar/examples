"""Pass captured state to the example's native identity guard."""

import json
import os
from pathlib import Path
import subprocess


REPORTER = (
    Path(__file__).resolve().parents[1]
    / ".build/report-curator/debug/ceph-saved-report"
)


def require_reporter():
    if REPORTER.is_symlink() or not REPORTER.is_file() or not os.access(REPORTER, os.X_OK):
        raise RuntimeError("Missing Ceph identity guard. Run make build-report-native")


def evaluate(mode, request):
    result = subprocess.run(
        [REPORTER, "--native-state", mode],
        input=json.dumps(request, allow_nan=False),
        text=True,
        capture_output=True,
        timeout=10,
    )
    if result.returncode:
        raise RuntimeError(result.stderr.strip())
    return json.loads(result.stdout)


def identities(value):
    return evaluate("identity", value)


def survivors(before, after, *, guest=None, replaced_osd=None):
    evaluate(
        "survivors",
        {"before": before, "after": after, "guest": guest, "replaced_osd": replaced_osd},
    )


def cold_reopen_check(before, after):
    evaluate("cold-reopen", {"before": before, "after": after})
