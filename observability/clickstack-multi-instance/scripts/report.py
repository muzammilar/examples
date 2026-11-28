"""Curate one completed case; retain hashes instead of raw operation bodies."""

import hashlib
import json
import math
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def main():
    identifier, resource_name = sys.argv[1:]
    if len(identifier) != 32 or any(c not in "0123456789abcdef" for c in identifier):
        raise ValueError("Expected a completed case ID")
    case = ROOT / "results/cases" / identifier
    output = {
        "case": identifier,
        "metadata": json.loads((case / "case.json").read_text()),
        "fixture": json.loads((case / "fixture.json").read_text()),
        "status": json.loads((case / "status.json").read_text()),
    }
    for name in [
        "source.json",
        "publication.json",
        "filesystem.json",
        "fault.json",
        "fault-other-roles.json",
        "metadata-before.json",
        "metadata-primary-killed.json",
        "metadata-elected-while-primary-down.json",
        "metadata-restored.json",
        "metadata-session-probes.json",
        "before/disk.json",
        "after/disk.json",
        "before/native-parts.json",
        "after/native-parts.json",
    ]:
        if (case / name).exists():
            output[name] = json.loads((case / name).read_text())
            if name in {
                "metadata-before.json",
                "metadata-elected-while-primary-down.json",
                "metadata-restored.json",
            }:
                native = output[name]
                output[name] = {
                    **{
                        k: native[k]
                        for k in ["set", "term", "myState", "date"]
                        if k in native
                    },
                    "members": [
                        {
                            k: member[k]
                            for k in [
                                "name",
                                "health",
                                "stateStr",
                                "self",
                                "optimeDate",
                                "lastAppliedWallTime",
                                "lastDurableWallTime",
                            ]
                            if k in member
                        }
                        for member in native["members"]
                    ],
                    "raw_sha256": hashlib.sha256(
                        (case / name).read_bytes()
                    ).hexdigest(),
                }
            if name == "fault.json":
                output[name]["api_probes"] = [
                    {k: v for k, v in r.items() if k in ["status", "replica", "error"]}
                    for r in output[name]["api_probes"]
                ]
    output["roles"] = {
        role: {
            "image_id": row["Image"],
            "container_id": row["Id"],
            "cpu_limit": row["HostConfig"]["NanoCpus"] / 1e9,
            "memory_limit_bytes": row["HostConfig"]["Memory"],
        }
        for role, row in json.loads((case / "roles.json").read_text()).items()
    }
    output["effective_backend_limits"] = {
        "cpu": sum(row["cpu_limit"] for row in output["roles"].values()),
        "memory_bytes": sum(
            row["memory_limit_bytes"] for row in output["roles"].values()
        ),
        "note": "Original case metadata memory value 12 GiB denotes the maximum budget; effective sum is 11.25 GiB, not an equal-memory performance comparison",
    }
    output["readbacks"] = {}
    for path in sorted((case / "readbacks").glob("*/readback.json")):
        value = json.loads(path.read_text())
        for signal in value["signals"].values():
            counts = signal["counts"]
            for key in ["missing_acknowledged_ids", "unexpected_ids"]:
                ids = counts.get(key) or []
                if len(ids) > 100:
                    ranges = []
                    for item in ids:
                        if ranges and item == ranges[-1][1]:
                            ranges[-1][1] += 1
                        else:
                            ranges.append([item, item + 1])
                    counts[key + "_count"] = len(ids)
                    counts[key + "_ranges_start_inclusive_end_exclusive"] = ranges
                    del counts[key]
        value["raw_report_sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()
        output["readbacks"][str(path.relative_to(case))] = value
    reads = case / "telemetry/reader/reads.jsonl"
    if reads.exists():
        from collections import Counter

        samples = [json.loads(line) for line in reads.read_text().splitlines()]
        output["live_reader"] = {
            "history_sha256": hashlib.sha256(reads.read_bytes()).hexdigest(),
            "counts": dict(
                Counter(
                    str(r.get("signal"))
                    + ":"
                    + str(r.get("kind"))
                    + ":"
                    + str(r.get("result"))
                    for r in samples
                )
            ),
            "scope": "Sampled direct native data reads, independent of the UI/API",
        }
    if reads.exists():
        durations = {}
        for row in samples:
            key = (
                str(row.get("signal"))
                + ":"
                + str(row.get("kind"))
                + ":"
                + str(row.get("result"))
            )
            durations.setdefault(key, []).append(row["query_ms"])
        output["live_reader"]["query_ms"] = {
            key: {
                "p"
                + str(p): sorted(values)[max(0, math.ceil(len(values) * p / 100) - 1)]
                for p in [50, 95, 99, 99.9]
            }
            for key, values in durations.items()
        }
    output["source_batches"] = {}
    for path in sorted((case / "telemetry").glob("*/requests.jsonl")):
        rows = [json.loads(line) for line in path.read_text().splitlines()]
        result = {
            "history_sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
            "scope": "HTTP batch admission ms; not per-record durable commit",
        }
        responses = [r for r in rows if r["event"] == "response"]
        for outcome in sorted({r["outcome"] for r in responses}):
            group = [r for r in responses if r["outcome"] == outcome]
            durations = sorted(r.get("http_ms", 0) for r in group)
            raw = sum(r["raw_bytes"] for r in group)
            wire = sum(r["wire_bytes"] for r in group)
            summary = {
                "batches": len(group),
                "raw_bytes": raw,
                "gzip_bytes": wire,
                "protobuf_gzip_ratio": raw / wire,
            }
            for percentile in [50, 95, 99, 99.9]:
                summary["http_ms_p" + str(percentile)] = durations[
                    max(0, math.ceil(len(durations) * percentile / 100) - 1)
                ]
            result[outcome] = summary
        output["source_batches"][path.parent.name] = result
    resource = ROOT / resource_name
    output["resources"] = json.loads(
        subprocess.check_output(
            [
                sys.executable,
                str(ROOT / "scripts/resource_report.py"),
                str(resource),
                output["metadata"]["kind"]
                + ":publish,"
                + output["metadata"]["kind"]
                + ":kill,"
                + output["metadata"]["kind"]
                + ":recovery",
            ],
            text=True,
        )
    )
    output["resource_history_sha256"] = hashlib.sha256(
        resource.read_bytes()
    ).hexdigest()
    (ROOT / "reports").mkdir(exist_ok=True)
    destination = ROOT / "reports" / (identifier + ".json")
    destination.write_text(json.dumps(output, indent=2) + "\n")
    print(destination)


if __name__ == "__main__":
    main()
