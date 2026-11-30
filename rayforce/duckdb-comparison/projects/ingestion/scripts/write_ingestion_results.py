"""Emit the native JSON report; historical JSON/Markdown files are never rewritten."""

import hashlib
from pathlib import Path
import subprocess
import sys

PROJECT = Path(__file__).resolve().parents[1]
OWNER = PROJECT.parents[1]
BINARY = PROJECT / ".build/ingestion-report/ingestion-report"
SOURCES = ("CMakeLists.txt", "main.cpp", "report.cpp", "report.hpp")


def identity():
    manifest = []
    for name in SOURCES:
        path = PROJECT / "ingestion-report" / name
        if not path.is_file() or path.resolve() != path:
            raise RuntimeError("Missing or linked ingestion publisher source")
        manifest.append(name + ":" + hashlib.sha256(path.read_bytes()).hexdigest() + "\n")
    if not BINARY.is_file() or BINARY.resolve() != BINARY:
        raise RuntimeError("Run make build-report-json in projects/ingestion")
    return (
        hashlib.sha256("".join(manifest).encode()).hexdigest(),
        hashlib.sha256(BINARY.read_bytes()).hexdigest(),
    )


def publish(benchmark_id, correctness_id):
    before = identity()
    compiled = subprocess.check_output(
        [BINARY, "--source-sha256"], text=True, timeout=10, env={}
    ).strip()
    if compiled != before[0]:
        raise RuntimeError("Stale ingestion publisher; run make build-report-json")
    result = subprocess.run(
        [BINARY, OWNER, benchmark_id, correctness_id],
        capture_output=True, text=True, timeout=120, env={},
    )
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Native ingestion publication failed")
    if identity() != before:
        raise RuntimeError("Ingestion publisher changed during reduction")
    print(result.stdout, end="")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        raise SystemExit("usage: write_ingestion_results.py BENCHMARK_RUN CORRECTNESS_RUN")
    publish(*sys.argv[1:])
