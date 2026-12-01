"""Produce a compact, evidence-linked report without copying raw histories."""

import hashlib
import json
import math
import os
import stat
import tempfile
from pathlib import Path
import subprocess
import sys

from correctness_evidence import CorrectnessEvidence

ROOT = Path(__file__).resolve().parents[1]


def timings(values):
    values = sorted(values)
    if not values:
        return {"samples": 0}
    return {
        "samples": len(values),
        "unit": "ms",
        "average": sum(values) / len(values),
        **{
            name: values[min(len(values) - 1, math.ceil(len(values) * fraction) - 1)]
            for name, fraction in [
                ("p50", 0.5),
                ("p95", 0.95),
                ("p99", 0.99),
                ("max", 1),
            ]
        },
    }


def collect_report():
    oracle = CorrectnessEvidence()
    admitted = oracle.check("report-admission", root=str(ROOT))
    frame = admitted["evidence"]
    actors = {
        role: {
            phase: {
                "timing": timings(group["durations_ms"]),
                "results": group["results"],
            }
            for phase, group in phases.items()
        }
        for role, phases in admitted["actor_groups"].items()
    }
    stream = Path(admitted["resource_stream"])
    resource_summary = json.loads(
        subprocess.check_output(
            [sys.executable, str(ROOT / "scripts/resource_report.py"), str(stream)],
            text=True,
        )
    )
    exact_json = lambda value: json.dumps(value, sort_keys=True, allow_nan=False)
    if exact_json(resource_summary["environment"]) != exact_json(
        admitted["resource_header"]
    ):
        raise RuntimeError("Resource stream environment changed: " + str(stream))
    manifest = {}
    for pattern in [
        "orders-workload/*.go",
        "orders-workload/go.*",
        "orders-workload/Dockerfile",
        "scripts/*.py",
        "resource-evidence/CMakeLists.txt",
        "resource-evidence/*.cpp",
        "correctness-evidence/CMakeLists.txt",
        "correctness-evidence/*.cpp",
        "config/*",
        "sql/*",
        "compose.yaml",
        "Makefile",
    ]:
        for path in ROOT.glob(pattern):
            manifest[str(path.relative_to(ROOT))] = hashlib.sha256(
                path.read_bytes()
            ).hexdigest()
    report = {
        "classification": "Level 3 focused recovery diagnostics; one successful sweep, no capacity ranking or physical-host HA claim",
        **frame,
        "operation_timings": actors,
        "resources": resource_summary,
        "measurement_gaps": [
            "Unrecognized raw phase labels remain separate buckets in operation_timings; they are not silently normalized. The current controller publishes phases atomically.",
            "Resource time series starts before snapshot/recovery, after source seeding. Native cumulative counters/high-water cover earlier work only for unrestarted roles; setup/seed phase averages are unavailable.",
            "Allocated disk space and compression are settled snapshots, not measured transient peak disk usage. No physical-device I/O latency/queue-depth or power-loss measurement.",
            "Rate-limited mutation/reader timings are diagnostics from one bounded successful sweep; they do not establish sustainable throughput or comparative tail latency.",
        ],
        "source_manifest_scope": "Current checkout at curation, including post-run atomic phase publication fix. Actor logs separately contain the actual Go build source manifest.",
        "source_sha256": manifest,
    }
    oracle.check(
        "report-bindings",
        root=str(ROOT),
        bindings=admitted["bindings"],
        roster=admitted["roster"],
    )
    return report


def publish(report):
    """Publish only the owned generated report after a durable private staging write."""
    directory = ROOT / ".build"
    if any(path.is_symlink() for path in (directory, *directory.parents)):
        raise RuntimeError("Refuse linked report output ancestry")
    directory.mkdir(exist_ok=True)
    destination = directory / "qualification.json"
    if destination.is_symlink() or (
        destination.exists() and not stat.S_ISREG(destination.lstat().st_mode)
    ):
        raise RuntimeError("Expected unlinked regular report output")
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="w",
            encoding="utf-8",
            prefix=".qualification-",
            dir=directory,
            delete=False,
        ) as stream:
            temporary = Path(stream.name)
            json.dump(report, stream, indent=2, allow_nan=False)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, destination)
        descriptor = os.open(directory, os.O_RDONLY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)
        descriptor = os.open(ROOT, os.O_RDONLY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)
    except BaseException as error:
        if temporary is not None:
            try:
                temporary.unlink(missing_ok=True)
            except OSError as cleanup_error:
                if hasattr(error, "add_note"):
                    error.add_note(
                        "Could not remove staged report: " + str(cleanup_error)
                    )
        raise
    return destination


def main():
    destination = publish(collect_report())
    print(destination.relative_to(ROOT))


if __name__ == "__main__":
    main()
