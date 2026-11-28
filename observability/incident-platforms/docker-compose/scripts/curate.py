"""Export compact evidence from a named completed case; never copy raw bodies."""

import hashlib
import json
import math
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def load(path):
    return json.loads(path.read_text())


def main():
    identifier = sys.argv[1]
    if len(identifier) != 32 or any(c not in "0123456789abcdef" for c in identifier):
        raise ValueError("Expected a preserved case ID")
    case = ROOT / "results/cases" / identifier
    result = {
        "case": identifier,
        "metadata": load(case / "case.json"),
        "fixture": load(case / "fixture.json"),
    }
    for name in [
        "status.json",
        "source.json",
        "monolith-recovery.json",
        "native-collector-recovery.json",
        "disk-before-ingest.json",
        "disk-after-actors.json",
        "disk-post-failure-audit.json",
    ]:
        if (case / name).exists():
            result[name] = load(case / name)
    killed = next(
        (
            case / name
            for name in ["monolith-killed.json", "native-collector-killed.json"]
            if (case / name).exists()
        ),
        None,
    )
    if killed is not None:
        row = load(killed)
        result["proven_fault"] = {
            "state": row["State"],
            "image": row["Image"],
            "reference": row["Config"]["Image"],
            "mounts": row["Mounts"],
        }
    if (case / "failure.txt").exists():
        result["failure"] = (case / "failure.txt").read_text()
    result["readbacks"] = {}
    bases = [case]
    if not result["metadata"].get("service", "").endswith("-persistent-queue"):
        bases.append(ROOT / "results/restart-audits")
    for base in bases:
        for report in base.rglob("readback.json"):
            value = load(report)
            if (
                value.get("fixture", {}).get("run") == result["fixture"]["run"]
                and value.get("backend") == result["metadata"]["backend"]
            ):
                for signal in value.get("signals", {}).values():
                    counts = signal.get("counts", {})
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
                            counts[key + "_ranges_start_inclusive_end_exclusive"] = (
                                ranges[:100]
                            )
                            counts[key + "_ranges_truncated"] = len(ranges) > 100
                            del counts[key]
                value["raw_report_sha256"] = hashlib.sha256(
                    report.read_bytes()
                ).hexdigest()
                result["readbacks"][str(report.relative_to(ROOT))] = value
    for resource in sys.argv[2:]:
        path = ROOT / resource
        output = subprocess.check_output(
            [
                sys.executable,
                str(ROOT / "scripts/resource_report.py"),
                str(path),
                "live-publish:,fault:,recovery:",
            ],
            text=True,
        )
        result.setdefault("resources", []).append(json.loads(output))
    result["raw_witnesses"] = {
        str(path.relative_to(ROOT)): hashlib.sha256(path.read_bytes()).hexdigest()
        for path in sorted(case.rglob("requests.jsonl"))
    }
    reads = case / result["metadata"]["backend"] / "reader/reads.jsonl"
    if reads.exists():
        from collections import Counter

        rows = [json.loads(line) for line in reads.read_text().splitlines()]
        counts = Counter()
        timings = {}
        ages = {}
        for row in rows:
            key = row["signal"] + ":" + row["kind"] + ":" + row["result"]
            counts[key] += 1
            timings.setdefault(key, []).append(row["query_ms"])
            if "sampled_ack_age_ms" in row:
                ages.setdefault(key, []).append(row["sampled_ack_age_ms"])

        def quantiles(groups):
            return {
                key: {
                    "p"
                    + str(p): sorted(values)[
                        max(0, math.ceil(len(values) * p / 100) - 1)
                    ]
                    for p in [50, 95, 99, 99.9]
                }
                for key, values in groups.items()
            }

        result["live_reader"] = {
            "history_sha256": hashlib.sha256(reads.read_bytes()).hexdigest(),
            "counts": dict(counts),
            "native_query_ms": quantiles(timings),
            "sampled_ack_age_ms": quantiles(ages),
            "scope": "Polled old/hot and selected recent ACK point queries; observed ACK age is not exact visibility latency or physical cold-read timing",
        }
    result["source_batches"] = {}
    for path in sorted(case.rglob("requests.jsonl")):
        rows = [json.loads(line) for line in path.read_text().splitlines()]
        responses = [row for row in rows if row["event"] == "response"]
        summary = {
            "timing_scope": "HTTP batch admission, not durable commit, visibility or per-record latency",
            "timer": "Go monotonic duration, reported ms; nanosecond representation does not establish nanosecond accuracy",
        }
        for outcome in sorted({row["outcome"] for row in responses}):
            group = [row for row in responses if row["outcome"] == outcome]
            durations = sorted(row.get("http_ms", 0) for row in group)
            summary[outcome] = {
                "batches": len(group),
                "http_ms_mean": sum(durations) / len(durations),
                "raw_bytes": sum(row["raw_bytes"] for row in group),
                "gzip_bytes": sum(row["wire_bytes"] for row in group),
            }
            for percentile in [50, 95, 99, 99.9]:
                summary[outcome]["http_ms_p" + str(percentile)] = durations[
                    max(0, math.ceil(len(durations) * percentile / 100) - 1)
                ]
            summary[outcome]["source_wire_compression_ratio"] = (
                summary[outcome]["raw_bytes"] / summary[outcome]["gzip_bytes"]
            )
        result["source_batches"][path.parent.name] = summary
    destination = ROOT / "reports" / (identifier + ".json")
    destination.parent.mkdir(exist_ok=True)
    destination.write_text(json.dumps(result, indent=2) + "\n")
    print(destination)


if __name__ == "__main__":
    main()
