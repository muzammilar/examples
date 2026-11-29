"""Publish bounded summaries; preserve full source witnesses in ignored results/."""

import json
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def load(path):
    return json.loads(path.read_text())


def main():
    evidence = ROOT / "results"
    cases = []
    directories = list((evidence / "cases").glob("*"))
    directories += list((evidence / "retired").glob("*/cases/*"))
    for path in sorted(directories):
        if not (path / "fixture.json").exists():
            continue
        row = {"run": path.name, "fixture": load(path / "fixture.json")}
        for name in ("case-status", "done-a", "done-b", "fenced-a", "object-stats"):
            file = path / f"{name}.json"
            if file.exists():
                row[name] = load(file)
        contract = path / "storage-contract.json"
        if contract.exists():
            row["storage_contract"] = {
                k: v for k, v in load(contract).items() if k != "trials"
            }
        row["final_cgroup_counters"] = {
            p.stem: load(p) for p in sorted(path.glob("cgroup-*.json"))
        }
        disk = path / "disk-samples.tsv"
        if disk.exists():
            values = [
                int(line.split()[1]) * 1024 for line in disk.read_text().splitlines()
            ]
            if values:
                row["whole_backend_allocated_bytes"] = {
                    "min": min(values),
                    "max": max(values),
                    "last": values[-1],
                }
        live = path / "live-reader.jsonl"
        if live.exists():
            samples = [json.loads(line) for line in live.read_text().splitlines()]
            row["live_reader"] = {
                "samples": len(samples),
                "visible": sum(r["visible"] for r in samples),
                "temporarily_missing": sum(not r["visible"] for r in samples),
            }
            visible_b = [
                r for r in samples if r["visible"] and r["key"].startswith("data/b/")
            ]
            if visible_b:
                opened = load(path / "opened-b.json")["opened_at_ns"]
                row["live_reader"]["first_successor_visibility_after_open_ms"] = (
                    visible_b[0]["at_ns"] - opened
                ) / 1e6
        cases.append(row)
    observations = []
    for raw in sorted(evidence.glob("resources-*.jsonl")):
        report = json.loads(
            subprocess.check_output(
                [sys.executable, str(ROOT / "scripts/resource_report.py"), str(raw)],
                text=True,
            )
        )
        observations.append(
            {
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
        )
    result = {
        "scope": "Level 3 local correctness and writer takeover; timings are diagnostics, not sustained comparative benchmarks",
        "cases": cases,
        "resource_observations": observations,
        "native_backend_version": (evidence / "builds/backend-version.log")
        .read_text()
        .splitlines()[0],
        "filesystem_environment": (
            evidence / "builds/environment-storage.log"
        ).read_text(),
        "effective_filer_rules": load(evidence / "effective-filer-rules.log"),
        "image_source_sha256": (ROOT / ".build/image-source.sha256").read_text(),
        "storage_accounting": "LZ4 enabled. Object bytes include WAL, SST, manifests, checkpoints and pending GC. Allocated bytes cover the entire backend and every retained case. Neither is an isolated codec compression ratio.",
        "unrun": [
            "replicated object-store HA",
            "physical power loss",
            "independent restore",
            "Kubernetes",
            "sustained object-store outage",
            "interrupted compaction/GC",
            "fair competitor benchmark",
        ],
    }
    output = ROOT / "reports/QUALIFICATION.json"
    output.write_text(json.dumps(result, indent=2) + "\n")
    print(output)


if __name__ == "__main__":
    main()
