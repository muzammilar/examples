"""Pass captured state to the example's native identity guard."""

import hashlib
import json
import os
from pathlib import Path
import subprocess


ROOT = Path(__file__).resolve().parents[1]
REPORTER = ROOT / ".build/report-curator/debug/ceph-saved-report"
SOURCE = ROOT / "scripts/report-curator"
INPUTS = (
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "src/main.rs",
    "src/audit.rs",
    "src/identity.rs",
    "src/traffic.rs",
    "src/runtime.rs",
)
TRAFFIC_SOURCE = (
    ROOT.parents[1] / "rustfs/s3-cluster/scripts/report-curator/src/traffic.rs"
)


def digest(path):
    if path.resolve() != path or not path.is_file():
        raise RuntimeError("Missing or linked Ceph report input: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    traffic_link = SOURCE / "src/traffic.rs"
    if not traffic_link.is_symlink() or traffic_link.resolve() != TRAFFIC_SOURCE:
        raise RuntimeError("Ceph traffic source link differs from the tracked target")
    inputs = "".join(
        digest(TRAFFIC_SOURCE if name == "src/traffic.rs" else SOURCE / name)
        for name in INPUTS
    )
    return hashlib.sha256(inputs.encode("ascii")).hexdigest(), digest(REPORTER)


def require_reporter():
    if (
        REPORTER.is_symlink()
        or not REPORTER.is_file()
        or not os.access(REPORTER, os.X_OK)
    ):
        raise RuntimeError("Missing Ceph identity guard. Run make build-report-native")
    before = identity()
    compiled = subprocess.check_output(
        [REPORTER, "--source-sha256"], env={}, text=True, timeout=10
    ).strip()
    if compiled != before[0] or identity() != before:
        raise RuntimeError("Ceph reporter is stale. Run make build-report-native")
    return before


def run_report(arguments, *, body=None, timeout=10):
    before = require_reporter()
    result = subprocess.run(
        [REPORTER, *arguments],
        input=body,
        text=True,
        capture_output=True,
        env={},
        timeout=timeout,
    )
    if identity() != before:
        raise RuntimeError("Ceph reporter changed during verification")
    if result.returncode:
        raise RuntimeError(result.stderr.strip())
    return json.loads(result.stdout)


def evaluate(mode, request):
    return run_report(
        ("--native-state", mode), body=json.dumps(request, allow_nan=False)
    )


def identities(value):
    return evaluate("identity", value)


def survivors(before, after, *, guest=None, replaced_osd=None):
    evaluate(
        "survivors",
        {
            "before": before,
            "after": after,
            "guest": guest,
            "replaced_osd": replaced_osd,
        },
    )


def cold_reopen_check(before, after):
    evaluate("cold-reopen", {"before": before, "after": after})


def runtime(mode, **request):
    """Check captured host observations without performing lifecycle actions."""
    return run_report(
        ("--runtime-state", mode), body=json.dumps(request, allow_nan=False)
    )
