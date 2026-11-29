"""Reduce immutable local evidence to a compact, reproducible qualification report."""

from collections import Counter, defaultdict
import hashlib
import json
import math
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
RESULTS = ROOT / "results"


def load(path):
    return json.loads(path.read_text())


def case_directories(results):
    cases = {}
    resolved = set()
    roots = [results / "cases", *sorted((results / "retired").glob("*/cases"))]
    for root in roots:
        for directory in sorted(root.glob("*")):
            if not (directory / "fixture.json").is_file():
                continue
            path = directory.resolve()
            if directory.name in cases or path in resolved:
                raise ValueError(f"Duplicate case identity/path: {directory}")
            cases[directory.name] = directory
            resolved.add(path)
    return cases


def rows(path):
    return (
        [json.loads(line) for line in path.read_text().splitlines()]
        if path.exists()
        else []
    )


def latency(values):
    values = sorted(values)
    if not values:
        return {"count": 0, "unit": "us"}
    return {
        "count": len(values),
        "unit": "us",
        "min": values[0],
        "max": values[-1],
        **{
            name: values[math.ceil(q * len(values)) - 1]
            for name, q in [("p50", 0.5), ("p95", 0.95), ("p99", 0.99), ("p999", 0.999)]
        },
    }


def case_report(directory):
    journal = rows(directory / "writer.jsonl") + rows(directory / "multipart.jsonl")
    reads = rows(directory / "live-reader.jsonl")
    ack_times = sorted(row["at_ns"] for row in journal if row["outcome"] == "ack")
    report = {
        "run": directory.name,
        "status": load(directory / "case-status.json"),
        "fixture": load(directory / "fixture.json"),
        "journal_sha256": hashlib.sha256(
            (directory / "writer.jsonl").read_bytes()
        ).hexdigest(),
        "outcomes": dict(Counter(row["outcome"] for row in journal)),
        "acknowledged_bytes": sum(
            row["item"]["bytes"] for row in journal if row["outcome"] == "ack"
        ),
        "max_ack_gap_s": max(
            (b - a for a, b in zip(ack_times, ack_times[1:])), default=0
        )
        / 1e9,
        "ambiguous": [
            row for row in journal if row["outcome"] not in ("ack", "invoked")
        ],
        "live_reads": {
            kind: {
                "outcomes": dict(
                    Counter(row["result"] for row in reads if row["kind"] == kind)
                ),
                "success_latency": latency(
                    [
                        row["latency_us"]
                        for row in reads
                        if row["kind"] == kind and row["result"] == "ok"
                    ]
                ),
            }
            for kind in sorted({row["kind"] for row in reads})
        },
    }
    for name in [
        "writer-done",
        "fault",
        "replacement-om",
        "repaired-while-target-down",
        "recovered-membership",
        "source-progress",
    ]:
        path = directory / f"{name}.json"
        if path.exists():
            report[name] = load(path)
    verifies = sorted(directory.glob("verify-*.json"))
    if verifies:
        report["final_logical_verification"] = load(verifies[-1])
    disk = defaultdict(list)
    path = directory / "disk-samples.tsv"
    if path.exists():
        for line in path.read_text().splitlines():
            parts = line.split("\t")
            if len(parts) >= 3 and parts[2].isdigit():
                disk[parts[1]].append(int(parts[2]) * 1024)
    report["allocated_data_directory_bytes_including_logs_and_metadata"] = {
        role: {"min": min(values), "max": max(values), "last": values[-1]}
        for role, values in disk.items()
    }
    return report


def resource_report(path):
    full = json.loads(
        subprocess.check_output(
            [sys.executable, str(ROOT / "scripts/resource_report.py"), str(path)],
            text=True,
        )
    )
    fields = [
        "name",
        "samples",
        "observed_s",
        "peak_memory_bytes",
        "sampled_mean_memory_bytes",
        "counter_deltas",
        "cpu_utilization_pct_one_core_average",
        "cpu_utilization_pct_one_core_min",
        "cpu_utilization_pct_one_core_max",
        "counter_resets",
    ]
    return {
        "raw": path.name,
        "environment": full["environment"],
        "sampled_aggregate_memory_peak_bytes": full[
            "sampled_aggregate_memory_peak_bytes"
        ],
        "actors": [
            {key: actor[key] for key in fields if key in actor}
            for actor in full["actors"]
        ],
        "limits": full["limits"],
    }


def io_counters(text):
    result = Counter()
    for line in text.splitlines():
        for field in line.split()[1:]:
            key, value = field.split("=")
            result[key] += int(value)
    return result


def main():
    cases = case_directories(RESULTS)
    resources = []
    for path in sorted(RESULTS.glob("resources-*.jsonl")):
        header = json.loads(path.open().readline())
        if header["command"][1] in (
            "up-case",
            "om-failover-case",
            "datanode-loss-case",
            "rolling-restart-case",
            "replica-check-case",
        ):
            resources.append(resource_report(path))
    io = load(sorted(RESULTS.glob("native-verification-io-*.json"))[-1])
    deltas = {}
    for role, before in io["before"].items():
        after = io["after"][role]
        if (before["container_id"], before["started_at"]) != (
            after["container_id"],
            after["started_at"],
        ):
            raise ValueError("I/O counter epoch changed")
        a, b = io_counters(before["io_stat"]), io_counters(after["io_stat"])
        delta = {key: b[key] - a[key] for key in a.keys() | b.keys()}
        if any(value < 0 for value in delta.values()):
            raise ValueError("I/O counters decreased")
        seconds = (after["observed_at_ns"] - before["observed_at_ns"]) / 1e9
        deltas[role] = {
            "observed_s": seconds,
            "counter_deltas": delta,
            "per_second": {key: value / seconds for key, value in delta.items()},
        }
    output = {
        "version": "Apache Ozone 2.2.2",
        "revision": "01e1be11f064b770dec1c0452f3e669e1125563f",
        "depth": 3,
        "backend_contract": load(ROOT / "config/backend-contract.json"),
        "client_config_sha256": hashlib.sha256(
            json.dumps(
                load(ROOT / "config/backend-contract.json")["client"], sort_keys=True
            ).encode()
        ).hexdigest(),
        "built_source_sha256": (ROOT / ".build/image-source.sha256").read_text(),
        "scope": "Single local Docker VM; paced closed-loop correctness/recovery diagnostics, not a repeated capacity comparison or physical power-loss proof",
        "cases": [case_report(path) for _, path in sorted(cases.items())],
        "native_replica_checks": [
            load(path) for path in sorted(RESULTS.glob("replica-summary-*.json"))
        ],
        "metadata_rolling_restarts": [
            load(path)
            for path in sorted(RESULTS.glob("metadata-rolling-restart-*.json"))
        ],
        "resources": resources,
        "native_cgroup_io_during_final_full_readback": deltas,
        "cleanup": [
            load(path)
            for path in sorted((RESULTS / "retired").glob("*/cleanup-complete.json"))
        ],
        "lifecycle_notes": [
            "docker-up, repeated up, test and down passed against retained acknowledged data after controller module moves.",
            "Initial docker-down removed all containers/networks/volumes and current workload image, then failed deleting an already-absent legacy image. Resumable cleanup was corrected and executed; original log retained.",
            "Individual OM-loss, DN-loss and replica-check targets executed; the expanded aggregate test-production target was not rerun as a single pipeline.",
            "Native rolling metadata restart failed strict continuous-read availability; subsequent replica/body verification passed.",
        ],
        "measurement_gaps": [
            "Physical disk media/class and host filesystem tunables not captured; Docker Desktop ext4-backed shared VM, not independent disks or AZs.",
            "No native codec compression ratio isolated; source gzip samples are not Ozone compression.",
            "Docker API lacks disk operation counts here; direct cgroup IOPS are measured only across final full verification, not retrospectively across the fault windows.",
            "Device I/O latency and queue depth unavailable; page cache can serve reads without physical disk reads.",
            "Fresh clients and old/recent objects do not establish physically cold storage.",
            "Single trials, deliberately paced writers, and no matched competitor runs: no qualified performance winner.",
        ],
    }
    target = ROOT / "reports/QUALIFICATION.json"
    target.write_text(json.dumps(output, indent=2) + "\n")
    print(target)


if __name__ == "__main__":
    main()
