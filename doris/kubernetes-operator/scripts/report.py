"""Curate executed operator findings without inventing benchmark qualification."""

import datetime
import json
import os
from pathlib import Path
import stat
import tempfile

import kube
from resource_evidence import ResourceEvidence


def read(path):
    return json.loads(path.read_text())


def collect_report():
    root = kube.ROOT / "results"
    native = max(
        (
            p
            for p in root.glob("native-*")
            if p.is_dir() and len(list(p.glob("*-effective-config.json"))) == 3
        ),
        key=lambda p: p.stat().st_mtime,
    )
    recoveries = {
        mode: read(
            max(
                root.glob(mode + "-recovery-*/result.json"),
                key=lambda p: p.stat().st_mtime,
            )
        )
        for mode in ("backend", "operator")
    }
    for mode, recovery in recoveries.items():
        if recovery["passed"] is not True:
            raise RuntimeError(f"{mode} recovery receipt did not pass")
    verifications = []
    for path in root.glob("verify-*/receipt.json"):
        result = read(path)
        bodies = [
            json.loads(line)
            for line in (path.parent / "job.log").read_text().splitlines()
            if line.startswith("{")
        ]
        if len(bodies) != 1:
            raise RuntimeError(f"expected one body verification in {path.parent}")
        result = {
            key: result[key]
            for key in ("mode", "revision", "replica_index", "elapsed_s")
        }
        result["body_check"] = bodies[0]
        verifications.append(result)
    for revision in (1, 2):
        replica_indices = {
            r["replica_index"] for r in verifications if r["revision"] == revision
        }
        if replica_indices != {0, 1, 2}:
            raise RuntimeError(f"revision {revision} lacks a complete replica check")
    topology = read(
        max(root.glob("native-topology-*.json"), key=lambda p: p.stat().st_mtime)
    )
    settings = {}
    evidence = ResourceEvidence()
    reduced = evidence.check("native", native)
    for path in native.glob("*-effective-config.json"):
        config = {r[0]: r[2] for r in read(path)}
        if config["num_cores"] != "1" or config["mem_limit"] != "2G":
            raise RuntimeError(f"unexpected native backend limits in {path}")
        settings[path.name.removesuffix("-effective-config.json")] = {
            k: config[k] for k in ("num_cores", "mem_limit")
        }
    histories = [
        evidence.check("history", path) for path in root.glob("resources-*.jsonl")
    ]
    docker = read(root / "docker-environment.json")
    environment = {
        k: docker.get(k)
        for k in (
            "NCPU",
            "MemTotal",
            "KernelVersion",
            "Architecture",
            "OperatingSystem",
            "Driver",
            "ServerVersion",
        )
    }
    environment.update(
        {
            "disk_class": "Docker Desktop VM overlay; underlying device unmeasured",
            "co_tenancy": "Only this example lab active; kind workers share one VM",
        }
    )
    report = {
        "environment": environment,
        "tested_at_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "qualification": "Initial quiesced-data correctness and recovery diagnostics; no performance comparison or production-readiness qualification",
        "pins": read(kube.ROOT / "config/upstream.json"),
        "versions": read(native / "versions.json"),
        "native_engine_versions": sorted({f["Version"] for f in topology["frontends"]}),
        "mysql_compatibility_version": (native / "version.tsv").read_text(),
        "effective_backend_settings": settings,
        "native_topology": topology,
        "full_body_verifications": verifications,
        "recoveries": recoveries,
        "native_storage_directories": reduced["storage"],
        "native_current_container_cgroups": reduced["cgroups"],
        "resource_histories": histories,
        "show_data_raw": (native / "data.tsv").read_text(),
        "show_create_table_raw": (native / "table.tsv").read_text(),
        "compression_ratio": {
            "value": None,
            "reason": "Native table stats are asynchronous and no matching native uncompressed/compressed payload counters were qualified; directory bytes include metadata and obsolete versions.",
        },
        "kernel_limits": {p.name: p.read_text() for p in native.glob("*-kernel.txt")},
        "source_inventory": read(kube.ROOT / ".build/source-inventory.json"),
        "failed_setup_findings": [
            "Initial kind all-platform import referenced missing foreign-platform content; explicit native-platform import succeeded.",
            "Pod-ready BEs initially returned No available backends; failed setup Job retained. A bounded native capacity gate succeeded without resetting storage or seeding early.",
        ],
        "limitations": [
            "All workers share one Docker VM; no independent host/power-loss or backup qualification.",
            "Eight hash tablets are triplicated on three BEs; capacity scale-out and tenant-exclusive placement are unqualified.",
            "Fresh Go Jobs do not clear native or shared VM caches; verified cold-read performance remains unrun.",
            "Finite bulk SQL commands each have one ACK; no external per-row witness or continuous writer during faults.",
            "CPU/Pod memory samples and current-container cgroup peaks differ; startup/exit gaps and counter resets make observed totals lower bounds.",
            "Network raw counters are saved but not aggregated; block I/O service latency, complete short-lived Go CPU/memory and whole build/import resource costs are incomplete.",
            "SHOW DATA can lag successful exact reads; it must not replace the independent row oracle or be treated as a compression measurement.",
            "Existing VM max_map_count is 262144; no privileged host sysctl changes. The small fixture does not qualify upstream production kernel sizing.",
            "Retained repeated setup, scaling, FE/whole-node/disk/quorum loss, partitions, upgrades, pressure, independent restore and fair comparative performance remain unrun.",
        ],
    }
    return report


def publish(report):
    """Replace only this example's generated report after a durable staging write."""
    root = kube.ROOT.absolute()
    directory = root / ".build"
    if any(path.is_symlink() for path in (directory, *directory.parents)):
        raise RuntimeError("Refuse linked report output ancestry")
    directory.mkdir(exist_ok=True)
    output = directory / "operator-report.json"
    if output.is_symlink() or (
        output.exists() and not stat.S_ISREG(output.lstat().st_mode)
    ):
        raise RuntimeError("Expected unlinked regular report output")
    text = json.dumps(report, indent=2) + "\n"
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="w",
            encoding="utf-8",
            prefix=".operator-report-",
            dir=directory,
            delete=False,
        ) as stream:
            temporary = stream.name
            stream.write(text)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, output)
        descriptor = os.open(directory, os.O_RDONLY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)
    finally:
        if temporary is not None:
            Path(temporary).unlink(missing_ok=True)
    return output


def main():
    return publish(collect_report())


if __name__ == "__main__":
    main()
