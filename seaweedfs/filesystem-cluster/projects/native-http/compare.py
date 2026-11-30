"""Bounded paired client-path comparison on this example's shared backend."""

import json
import os
from pathlib import Path
import time
import uuid

import http_project as http
import native_report
import report


def events(output):
    return [json.loads(line) for line in output.splitlines()]


def summarize(rows, event, count, identity=None):
    return native_report.summarize(rows, event, count, identity)


def main():
    identity = report.reporter_identity()
    count = int(os.environ.get("COMPARE_FILES", "256"))
    if not 1 <= count <= 1024:
        raise ValueError("COMPARE_FILES must be between 1 and 1024")
    parent_path = http.ROOT / "results/fixture.json"
    api_path = http.ROOT / "results/native-http/fixture.json"
    parent = json.loads(parent_path.read_text())
    api = json.loads(api_path.read_text())
    if parent["stage"] != "ready" or api["stage"] != "ready":
        raise RuntimeError("Both paths require a passing correctness baseline")
    directory = (
        http.ROOT / "results/native-http" / ("comparison-" + str(time.time_ns()))
    )
    directory.mkdir()
    http.lab.save(directory / "status.json", {"passed": False})
    http.lab.audit(directory)
    measurements = []
    for repeat in range(3):
        run = uuid.uuid4().hex
        cell = directory / ("repeat-" + str(repeat + 1))
        cell.mkdir()
        order = ("fuse", "http") if repeat % 2 == 0 else ("http", "fuse")
        for backend in order:
            if backend == "fuse":
                parent["runs"].append(run)
                http.lab.save(parent_path, parent)
                output = http.lab.execute("writer", "seed", run, count, 262144)
                (cell / "fuse-seed.log").write_text(output)
                rows = events(output)
                output = http.lab.execute("reader", "verify", run)
                (cell / "fuse-read.log").write_text(output)
                read_rows = events(output)
            else:
                api["runs"].append(run)
                api["run_counts"][run] = count
                http.lab.save(api_path, api)
                output = http.execute("seed", run, count, 262144)
                (cell / "http-seed.log").write_text(output)
                rows = events(output)
                output = http.execute("verify", run, "http://filer1:8888")
                (cell / "http-read.log").write_text(output)
                read_rows = events(output)
            measurements.append(
                {
                    "repeat": repeat + 1,
                    "backend": backend,
                    "run": run,
                    "order": list(order),
                    "write": summarize(rows, "ack", count, identity),
                    "read": summarize(
                        read_rows, "body_read" if backend == "fuse" else "read", count, identity
                    ),
                }
            )
    verified = http.lab.audit(directory)
    aggregate = native_report.aggregate(measurements, identity)
    result = {
        "selected_depth": 3,
        "metric_reducer": {"source_sha256": identity[0], "binary_sha256": identity[1]},
        "files_per_trial": count,
        "payload_bytes": 262144,
        "trials": measurements,
        "aggregate": aggregate,
        "verified": verified,
        "classification": "Short single-worker warm/read-after-write comparison, not saturation or production-tail qualification",
        "same_bytes_per_pair": True,
        "limits": [
            "FUSE performs staging/file fsync/rename/directory fsync; HTTP uses a size-checked PUT receipt with fsync=true. Publication semantics differ.",
            "Native HTTP payloads pass through the filer; FUSE uses metadata RPCs and direct volume I/O. This is a complete access-path comparison, not an isolated FUSE-overhead measurement.",
            "Both FUSE mounts remain running during all trials; idle watch/cache costs are common co-tenancy.",
            f"Only {count} operations per cell; p99 is a small-sample observation and p99.9 unavailable.",
            "Rates exclude generation, external-witness fsync, connection setup and orchestration. Recent writes with no explicit cache eviction; physical cache residency is unverified. Fresh processes do not establish physical cold-read performance.",
        ],
    }
    http.lab.save(directory / "result.json", result)
    http.lab.save(directory / "status.json", {"passed": True})
    print(
        json.dumps({"passed": True, "evidence": str(directory), "aggregate": aggregate})
    )


if __name__ == "__main__":
    main()
