"""Curate bounded Kubernetes evidence; never rank diagnostics as capacity results."""

from collections import Counter, defaultdict
import json
import hashlib
import math
import os
from pathlib import Path
import sys


def quantiles(values):
    if not values:
        return None
    values = sorted(values)
    return {
        "count": len(values),
        "min": values[0],
        "max": values[-1],
        "mean": sum(values) / len(values),
        **{
            name: values[max(0, math.ceil(len(values) * fraction) - 1)]
            for name, fraction in [("p50", 0.5), ("p95", 0.95), ("p99", 0.99)]
        },
    }


def resource_summary(path):
    previous = {}
    cpu, memory = [], []
    totals = defaultdict(float)
    unavailable = set()
    images = set()
    for line in path.read_text().splitlines():
        row = json.loads(line)
        if row["type"] != "sample":
            continue
        aggregate_memory = 0
        has_memory = False
        for actor in row["actors"]:
            images.add(actor["image_id"])
            value = actor["counters"]
            if value.get("unavailable"):
                unavailable.update(value["unavailable"])
                continue
            usage = dict(item.split() for item in value.get("cpu.stat", []))
            if not usage or not value.get("memory.current"):
                unavailable.add("CPU or memory counter absent")
                continue
            aggregate_memory += int(value["memory.current"][0])
            has_memory = True
            io = defaultdict(int)
            for device in value.get("io.stat", []):
                for item in device.split()[1:]:
                    key, number = item.split("=")
                    io[key] += int(number)
            if not value.get("io.stat"):
                unavailable.add("No device I/O attribution for some containers")
            cid = actor["container_id"]
            now = (row["monotonic_ns"], int(usage["usage_usec"]), io)
            if cid in previous:
                old = previous[cid]
                seconds = (now[0] - old[0]) / 1e9
                cpu_seconds = (now[1] - old[1]) / 1e6
                if seconds <= 0 or cpu_seconds < 0:
                    raise ValueError(
                        "Nonmonotonic counters within one container identity"
                    )
                cpu.append(cpu_seconds / seconds * 100)
                totals["cpu_core_seconds"] += cpu_seconds
                for key, number in io.items():
                    delta = number - old[2].get(key, 0)
                    if delta < 0:
                        raise ValueError("Device I/O counter reset within one identity")
                    totals[key] += delta
            previous[cid] = now
        if has_memory:
            memory.append(aggregate_memory)
    return {
        "cpu_pct_one_core_per_container_interval": quantiles(cpu),
        "aggregate_sampled_memory_bytes": quantiles(memory),
        "sampled_counter_deltas": dict(totals),
        "image_ids": sorted(images),
        "unavailable": sorted(unavailable),
        "scope": "All example namespace actors, not host overhead; same-container deltas only; excludes time before first/after last sample and restart gaps. Device counters are not proof of physical media I/O.",
    }


def compact_readback(path):
    value = json.loads(path.read_text())
    for result in value.get("signals", {}).values():
        counts = result.get("counts", {})
        for key in list(counts):
            if isinstance(counts[key], list):
                items = counts.pop(key)
                counts[key + "_count"] = len(items)
                if items:
                    counts[key + "_sample"] = items[:20]
    value["raw_report_sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()
    value["raw_report_path"] = str(path.relative_to(path.parents[3]))
    return value


def curate(case):
    audits = sorted(
        (case / "readbacks").glob("*/readback.json"), key=lambda p: p.stat().st_mtime_ns
    )
    result = {
        "run": case.name,
        "case": json.loads((case / "case.json").read_text()),
        "status": json.loads((case / "status.json").read_text()),
        "fixture": json.loads((case / "fixture.json").read_text()),
        "readback": compact_readback(audits[0]) if audits else None,
        "later_readbacks": [compact_readback(p) for p in audits[1:]],
        "resources": resource_summary(case / "resources.jsonl"),
        "signals": {},
        "performance_scope": "Level-3 correctness/recovery diagnostics; not a repeated capacity benchmark",
    }
    for signal in ["metrics", "logs", "traces"]:
        rows = [
            json.loads(line)
            for line in (case / "data" / signal / "requests.jsonl")
            .read_text()
            .splitlines()
        ]
        responses = [r for r in rows if r["event"] == "response"]
        raw = sum(r["raw_bytes"] for r in responses)
        wire = sum(r["wire_bytes"] for r in responses)
        result["signals"][signal] = {
            "requests": len(responses),
            "raw_bytes": raw,
            "gzip_wire_bytes": wire,
            "raw_to_gzip_ratio": raw / wire if wire else None,
            "request_latency_ms": quantiles(
                [r["http_ms"] for r in responses if "http_ms" in r]
            ),
            "latency_scope": "HTTP admission per batch: 1000 metrics/logs or 30 spans, not per record or durable visibility",
            "compression_scope": "OTLP request payload; not native on-disk codec ratio",
        }
    reader = case / "data/reader/reads.jsonl"
    if reader.exists():
        rows = [json.loads(line) for line in reader.read_text().splitlines()]
        result["live_reads"] = {
            signal: {
                kind: {
                    "outcomes": dict(
                        Counter(
                            r["result"]
                            for r in rows
                            if r["signal"] == signal and r["kind"] == kind
                        )
                    ),
                    "query_latency_ms": quantiles(
                        [
                            r["query_ms"]
                            for r in rows
                            if r["signal"] == signal and r["kind"] == kind
                        ]
                    ),
                }
                for kind in ["recent", "old"]
            }
            for signal in ["metrics", "logs", "traces"]
        }
    for phase in ["before", "after"]:
        path = case / ("storage-" + phase) / "storage.json"
        if path.exists():
            result["storage_" + phase] = json.loads(path.read_text())
    for filename in ["recovery.json", "status-first-attempt.json"]:
        if (case / filename).exists():
            result[filename.removesuffix(".json")] = json.loads(
                (case / filename).read_text()
            )
    return result


if __name__ == "__main__":
    root = Path(os.environ["INCIDENT_LAB_DIR"])
    for name in sys.argv[1:]:
        case = root / "results/cases" / name
        report = curate(case)
        for metadata_file in [
            "environment.json",
            "kubernetes-version.json",
            "contract.json",
        ]:
            snapshot = case / metadata_file
            if snapshot.exists():
                report[metadata_file.removesuffix(".json")] = json.loads(
                    snapshot.read_text()
                )
            elif (root / "results" / metadata_file).exists():
                report.setdefault("metadata_limitations", []).append(
                    metadata_file
                    + ": legacy case has no frozen per-case snapshot; lab-level capture may postdate it"
                )
                report[metadata_file.removesuffix(".json")] = json.loads(
                    (root / "results" / metadata_file).read_text()
                )
        target = root / "reports" / (name + ".json")
        target.parent.mkdir(exist_ok=True)
        target.write_text(json.dumps(report, indent=2) + "\n")
        print(target)
