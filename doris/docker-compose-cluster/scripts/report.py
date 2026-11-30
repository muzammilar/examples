"""Curate bounded functional/recovery evidence; do not rank performance."""

import hashlib
import json
from pathlib import Path
from resource_evidence import ResourceEvidence

ROOT = Path(__file__).resolve().parents[1]
RESULTS = ROOT / "results"


def read(path):
    return json.loads((RESULTS / path).read_text())


def resources(path):
    return ResourceEvidence().check("resources", path=path)


def main():
    recoveries = sorted(RESULTS.glob("backend-recovery-*/completed.json"))
    complete = recoveries[-1].parent
    native = read("native-topology.json")
    evidence = ResourceEvidence()
    folded = evidence.check("storage", path=RESULTS / "final-storage-cgroups.json")
    storage = folded["storage"]
    sources = [
        "docker-compose.yml",
        "orders-workload/main.go",
        "docker/Dockerfile.fe",
        "docker/Dockerfile.be",
    ]
    attempts = [
        json.loads(line)
        for line in (complete / "read-attempts.jsonl").read_text().splitlines()
    ]
    first_failure = next(attempt for attempt in attempts if attempt["code"] != 0)
    table_lines = (RESULTS / "native-table-storage.txt").read_text().splitlines()
    table_header = next(
        i
        for i, line in enumerate(table_lines)
        if line.startswith("TableName\tIndexName\tSize")
    )
    table_size = table_lines[table_header + 1].split("\t")[2]
    report = {
        "date": "2026-11-26",
        "classification": "functional-recovery-diagnostics",
        "engine_versions": sorted({b["Version"] for b in native["backends"]}),
        "topology": read("topology-verdict.json"),
        "revision_1_all_replica_reads": [
            read(f"replica-{i}-revision-1.json") for i in range(3)
        ],
        "revision_2_all_replica_reads": [
            read(f"replica-{i}-revision-2.json") for i in range(3)
        ],
        "strict_immediate_outage_query": {
            "status": "FAILED",
            "error": "RpcException: send fragments failed; UNAVAILABLE, dead backend 172.30.42.21",
            "first_error_duration_s_in_followup": first_failure["duration_s"],
            "evidence": "results/failed-immediate-backend-read/",
        },
        "bounded_recovery": json.loads((complete / "outage-receipt.json").read_text()),
        "restored_replica_verification": json.loads(
            (complete / "completed.json").read_text()
        ),
        "storage": storage,
        "native_effective_backend_config": folded["native_effective_backend_config"],
        "native_table_size_display_after_revision2": table_size
        + " across 24 replica records; asynchronous metadata observation",
        "native_compression_ratio": None,
        "resource_phases": [
            evidence.check("resources", path=p)
            for p in sorted(RESULTS.glob("resources-*.jsonl"))
        ],
        "source_sha256": {
            p: hashlib.sha256((ROOT / p).read_bytes()).hexdigest() for p in sources
        },
        "limitations": [
            "No performance comparison or capacity qualification. Level-3 competitive trials are pending.",
            "Raw counters miss work before/after actor samples; short-lived Go actors may not have two samples. All deltas are observed lower bounds.",
            "A restarted backend resets counters. Final lifetime I/O-operation counts are not phase-specific IOPS.",
            "Docker raw stats expose byte counters but not I/O-operation counts or device latency on this host; final native cgroup snapshots supply lifetime operation counts only.",
            "Storage is one point after an update; includes internal tables, obsolete versions and temporary/native files. Not settled compaction space or a codec compression ratio.",
            "Network aggregation counts inter-role traffic at send and receive endpoints; do not interpret both as external ingress.",
            "Quiesced committed-data recovery only; no live producer or durable per-record ACK journal.",
            "Single physical host; permanent disk loss, partitions, quorum loss, FE leadership failover, independent restore and operator coverage remain pending.",
            "Initial topology controller used LastFailedVersion instead of released LstFailedVersion. It failed after three body checks passed; preserved data was rechecked after correction.",
        ],
    }
    (ROOT / "reports/INITIAL_RESULTS.json").write_text(
        json.dumps(report, indent=2) + "\n"
    )
    print(
        json.dumps(
            {
                "report": "reports/INITIAL_RESULTS.json",
                "storage_bytes": folded["storage_bytes"],
            }
        )
    )


if __name__ == "__main__":
    main()
