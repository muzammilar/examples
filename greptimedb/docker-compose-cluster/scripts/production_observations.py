"""Adapt the live Python observer to the example-owned Rust reporter."""

from datetime import datetime, timezone
import json
from pathlib import Path
import subprocess


def timestamp(value):
    if isinstance(value, (int, float)):
        return datetime.fromtimestamp(value, timezone.utc)
    return datetime.fromisoformat(value.replace("Z", "+00:00"))


def summarize(writer_path, reader_path, markers, finished_at):
    root = Path(__file__).absolute().parents[1]
    build = root / ".build" / "observation-report"
    program = build / "debug" / "greptime-observation-report"
    if not program.is_file() or any(
        p.is_symlink() for p in (program, program.parent, build, build.parent)
    ):
        raise RuntimeError("Run make build-observation-report to install the local reporter")
    bounds = {
        "markers": [{"phase": name, "at": at.isoformat()} for name, at in markers],
        "finished_at": finished_at.isoformat(),
    }
    output = subprocess.run(
        [program, writer_path, reader_path],
        input=json.dumps(bounds),
        text=True,
        capture_output=True,
        timeout=30,
    )
    if output.returncode:
        raise RuntimeError(output.stderr.strip() or "Greptime observation report failed")
    return json.loads(output.stdout)
