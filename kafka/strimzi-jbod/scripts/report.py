"""Bounded-memory complete live-delivery reconciliation and phase histograms."""

from collections import Counter
import gzip
import hashlib
import json
import math
import os
from pathlib import Path
import subprocess

REPORT_SOURCES = (
    "CMakeLists.txt", "main.cpp", "report.cpp", "report.hpp", "topology.cpp", "physical.cpp", "disk.cpp",
    "process.cpp", "job.cpp", "mirror_process.cpp",
)
EXAMPLE = Path(__file__).absolute().parents[1]


def events(path):
    with gzip.open(path, "rt") as stream:
        for line in stream:
            yield json.loads(line)


class Histogram:
    def __init__(self):
        self.bins = Counter()
        self.count = 0
        self.first = None
        self.last = None
        self.longest_gap = 0

    def add(self, seconds, timestamp):
        if not math.isfinite(seconds) or seconds < 0:
            raise ValueError("invalid measured latency")
        self.bins[math.ceil(seconds * 1_000_000)] += 1
        self.count += 1
        if self.first is None:
            self.first = timestamp
        if self.last is not None:
            self.longest_gap = max(self.longest_gap, timestamp - self.last)
        self.last = timestamp

    def summary(self, duration):
        ordered = sorted(self.bins.items())

        def percentile(fraction):
            threshold = math.ceil(self.count * fraction)
            accumulated = 0
            for bucket, count in ordered:
                accumulated += count
                if accumulated >= threshold:
                    return bucket / 1000
            return None

        return {
            "count": self.count,
            "rate_per_second": self.count / duration if duration else None,
            "p50_ms": percentile(0.5),
            "p99_ms": percentile(0.99),
            "longest_completion_gap_seconds": self.longest_gap,
            "latency_resolution_microseconds": 1,
        }


def source_hashes():
    source = EXAMPLE / "order-history-report"
    return {
        name: hashlib.sha256((source / name).read_bytes()).hexdigest()
        for name in REPORT_SOURCES
    }


def require_reporter():
    binary = EXAMPLE / ".build/order-history-report/order-history-report"
    if (
        binary.resolve() != binary
        or not binary.is_file()
        or not os.access(binary, os.X_OK)
    ):
        raise RuntimeError("run make check-order-history-report in this example first")
    hashes = "".join(source_hashes().values())
    source_sha = hashlib.sha256(hashes.encode("ascii")).hexdigest()
    compiled = subprocess.check_output(
        [str(binary), "--source-sha256"], text=True, env={}, timeout=10
    )
    if compiled.strip() != source_sha:
        raise RuntimeError(
            "order history reporter is stale; run make check-order-history-report"
        )
    return binary, hashlib.sha256(binary.read_bytes()).hexdigest()


def _run_reporter(arguments, *, body=None, expected_sha=None):
    binary, digest = require_reporter()
    if expected_sha is not None and digest != expected_sha:
        raise RuntimeError("order history reporter changed during the experiment")
    completed = subprocess.run(
        [str(binary), *arguments],
        input=body,
        text=True,
        capture_output=True,
        env={},
        timeout=300,
    )
    if completed.returncode == 2:
        raise ValueError(completed.stderr.strip())
    completed.check_returncode()
    if require_reporter()[1] != digest:
        raise RuntimeError("order history reporter changed while reading evidence")
    return json.loads(completed.stdout)


def run_report(root, plan, phases, *, mode, expected_sha=None):
    body = json.dumps(
        {"root": str(Path(root).absolute()), "plan": plan, "phases": phases, "mode": mode},
        allow_nan=False,
    )
    return _run_reporter([], body=body, expected_sha=expected_sha)


def summarize_cri(path, *, expected_sha=None):
    return _run_reporter(["--cri-resources", str(path)], expected_sha=expected_sha)


def reconcile(root, plan, phases, *, expected_sha=None):
    return run_report(root, plan, phases, mode="same-log", expected_sha=expected_sha)


def native_topology(mode, *, expected_sha=None, **fields):
    return _run_reporter(
        ["--native-topology"],
        body=json.dumps({"mode": mode, **fields}, allow_nan=False),
        expected_sha=expected_sha,
    )


def physical_capture(
    root, path, case_id, records, physical_sha256, journal, intent_sha256,
    *, expected_sha=None,
):
    return _run_reporter(
        ["--physical-capture"],
        body=json.dumps(
            dict(
                root=str(root.absolute()), path=str(path.absolute()),
                case_id=case_id, records=records, physical_sha256=physical_sha256,
                journal=str(journal.absolute()), intent_sha256=intent_sha256,
            ),
            allow_nan=False,
        ),
        expected_sha=expected_sha,
    )


def validate_capture_intents(root, journal, case_id, *, expected_sha=None):
    return _run_reporter(
        ["--physical-capture"],
        body=json.dumps(
            dict(root=str(root.absolute()), journal=str(journal.absolute()),
                 case_id=case_id, intents_only=True),
            allow_nan=False,
        ),
        expected_sha=expected_sha,
    )
