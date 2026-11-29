"""Summarize observed outcomes, keeping native failed setup attempts visible."""

import json
import math
from pathlib import Path
import subprocess
import sys
import zlib

ROOT = Path(__file__).resolve().parents[1]


def load(path):
    return json.loads(path.read_text())


def quantiles(values):
    values.sort()
    if not values:
        return {"count": 0}
    result = {
        "count": len(values),
        "min": values[0],
        "max": values[-1],
        "unit": "ns",
        "definition": "nearest rank",
    }
    for name, q in (("p50", 0.5), ("p95", 0.95), ("p99", 0.99), ("p999", 0.999)):
        result[name] = values[math.ceil(q * len(values)) - 1]
    return result


def main():
    evidence = ROOT / "results"
    paths = list((evidence / "cases").glob("*"))
    paths += list((evidence / "retired").glob("*/cases/*"))
    cases = []
    for path in sorted(paths):
        if not (path / "fixture.json").exists():
            continue
        row = {"run": path.name, "fixture": load(path / "fixture.json")}
        for name in (
            "case-status",
            "producer-done",
            "fault-state",
            "restarted-server-state",
            "initial-redundancy",
            "final-redundancy",
            "verified-during-outage",
        ):
            if (path / f"{name}.json").exists():
                row[name] = load(path / f"{name}.json")
        verifications = sorted(path.glob("verify-*.json"))
        row["verifications"] = [load(p) for p in verifications]
        filtered = sorted(path.glob("filtered-queries-*.json"))
        if filtered:
            row["filtered_queries_latest"] = load(filtered[-1])
        expected = {}
        durations = []
        acknowledged = 0
        raw_ack_bytes = 0
        compressed_ack_bytes = 0
        compressor = zlib.compressobj(level=6, wbits=31)
        journal = path / "producer.jsonl"
        if journal.exists():
            for line in journal.read_text().splitlines():
                record = json.loads(line)
                if record["outcome"] != "ack":
                    continue
                durations.append(record["elapsed_ns"])
                acknowledged += len(record["events"])
                for event in record["events"]:
                    encoded = json.dumps(event, separators=(",", ":")).encode() + b"\n"
                    raw_ack_bytes += len(encoded)
                    compressed_ack_bytes += len(compressor.compress(encoded))
                    key = event["order_id"]
                    if (
                        key not in expected
                        or event["version"] > expected[key]["version"]
                    ):
                        expected[key] = event
            compressed_ack_bytes += len(compressor.flush())
            row["source_event_compressibility"] = {
                "method": "gzip level 6, streaming actual ACKed event JSONL; reference corpus metric, not Pinot codec",
                "raw_bytes": raw_ack_bytes,
                "compressed_bytes": compressed_ack_bytes,
                "raw_over_compressed": raw_ack_bytes / compressed_ack_bytes,
            }
            row["acknowledged_events"] = acknowledged
            row["acknowledged_entities"] = len(expected)
            row["ack_batch_latency_nearest_rank"] = quantiles(durations)
            row["logical_latest_json_bytes"] = sum(
                len(json.dumps(e, separators=(",", ":")).encode())
                for e in expected.values()
            )
        row["final_cgroup_counters"] = {
            p.stem: load(p) for p in sorted(path.glob("cgroup-*.json"))
        }
        disk = path / "disk-samples.tsv"
        if disk.exists():
            by_role = {}
            for line in disk.read_text().splitlines():
                fields = line.split()
                if len(fields) < 4 or fields[2] == "unavailable":
                    continue
                by_role.setdefault(fields[1], []).append(int(fields[2]) * 1024)
            row["allocated_bytes_by_role_all_retained_tables"] = {
                role: {"min": min(values), "max": max(values), "last": values[-1]}
                for role, values in by_role.items()
            }
        reader = path / "live-reader.jsonl"
        if reader.exists():
            samples = [json.loads(line) for line in reader.read_text().splitlines()]
            row["live_reader"] = {
                "queries": len(samples),
                "ok": sum(r["result"] == "ok" for r in samples),
                "fail": sum(r["result"] == "fail" for r in samples),
                "max_lagging_entities": max(
                    (r.get("lagging_entities", 0) for r in samples), default=0
                ),
                "query_latency_ns": quantiles([r["query_ns"] for r in samples]),
                "error_examples": list(
                    dict.fromkeys(r["error"] for r in samples if r.get("error"))
                )[:3],
            }
        configs = sorted(path.glob("config-*.json"))
        if configs:
            row["effective_config"] = load(configs[-1])
        cases.append(row)
    latest_observations = {}
    for raw in sorted(evidence.glob("resources-*.jsonl")):
        report = json.loads(
            subprocess.check_output(
                [sys.executable, str(ROOT / "scripts/resource_report.py"), str(raw)],
                text=True,
            )
        )
        latest_observations[tuple(report["environment"]["command"])] = {
            "raw": raw.name,
            "environment": report["environment"],
            "sampled_aggregate_memory_peak_bytes": report[
                "sampled_aggregate_memory_peak_bytes"
            ],
            "actors": [
                {
                    k: v
                    for k, v in a.items()
                    if k != "container_lifetime_counters_at_last_sample"
                }
                for a in report["actors"]
            ],
            "limits": report["limits"],
        }
    observations = list(latest_observations.values())
    output = {
        "scope": "Level 3 local server failure and exact latest-state recovery. Diagnostic timings, no sustained cross-system winner.",
        "cases": cases,
        "resource_observations": observations,
        "image_source_sha256": (ROOT / ".build/image-source.sha256").read_text(),
        "filesystem_environment": (
            evidence / "builds/environment-storage.log"
        ).read_text(),
        "representative_native_segment_metadata": (
            evidence / "builds/segment-metadata.log"
        ).read_text(),
        "accounting_limits": [
            "Directory bytes include older versions, completed/consuming segments, indexes and all retained tables. Server copies, controller archives and Kafka logs are separate roles, not a codec ratio.",
            "The original producer summaries used a floor percentile; ACK journal timings above are independently recalculated with nearest rank. Raw summaries remain preserved.",
            "First/repeated filters use an already queried backend, not physical cold storage. Short diagnostics do not establish a performance winner.",
            "IOPS/device latency absent from Docker counters is unavailable, not zero.",
        ],
        "unrun": [
            "Kubernetes/Helm",
            "minimal single node",
            "Kafka or metadata quorum loss",
            "permanent disk replacement",
            "independent backup restore",
            "scale/rebalance/upgrades",
            "retention pressure",
            "matched competitor benchmark",
        ],
    }
    target = ROOT / "reports/QUALIFICATION.json"
    target.write_text(json.dumps(output, indent=2) + "\n")
    print(target)


if __name__ == "__main__":
    main()
