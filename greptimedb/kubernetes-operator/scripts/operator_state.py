"""Run pure readiness guards in this example's existing Rust observation tool."""

import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).absolute().parents[1]


def request(flag, mode, value):
    build = ROOT / ".build/observation-report"
    program = build / "debug/greptime-observation-report"
    if not program.is_file() or any(
        p.is_symlink() for p in (program, program.parent, build, build.parent)
    ):
        raise RuntimeError(
            "Run make build-observation-report before checking operator state"
        )
    result = subprocess.run(
        [program, flag, mode],
        input=json.dumps(value, allow_nan=False),
        text=True,
        capture_output=True,
        timeout=30,
        env={},
    )
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Operator state guard failed")
    return json.loads(result.stdout)


def evaluate(mode, value):
    value = request("--operator-state", mode, value)
    if type(value) is not bool:
        raise RuntimeError("Operator state guard did not return a Boolean")
    return value


def region_state(mode, **value):
    return request("--region-state", mode, value)


def disruption_state(mode, **value):
    return request("--disruption-state", mode, value)
