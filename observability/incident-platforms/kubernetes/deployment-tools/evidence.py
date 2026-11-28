"""Frozen source histories, native readback and persistent-volume evidence."""

import hashlib
import json
import os
from pathlib import Path
import re
import uuid
from lab import CONFIG, CLUSTER, ROOT, RESULTS, kubectl, node, save
from jobs import workload_job, finish_job


def cases():
    generation = node()["Id"]
    return [
        p.parent
        for p in sorted((RESULTS / "cases").glob("*/case.json"))
        if json.loads(p.read_text())["cluster_generation"] == generation
    ]


def case_metadata(path):
    value = json.loads((path / "case.json").read_text())
    if (
        value["system"] != CONFIG["system"]
        or value["cluster_generation"] != node()["Id"]
    ):
        raise RuntimeError("Case belongs to a different backend or cluster generation")
    return value


def fence(path):
    hashes = {
        signal: hashlib.sha256(
            (path / "data" / signal / "requests.jsonl").read_bytes()
        ).hexdigest()
        for signal in ["metrics", "logs", "traces"]
    }
    target = path / "data/fenced.json"
    if target.exists():
        if json.loads(target.read_text())["histories"] != hashes:
            raise RuntimeError("Frozen source histories changed")
        return
    save(target, {"actors_stopped": True, "histories": hashes})


def audit(path):
    case_metadata(path)
    if not (path / "data/fenced.json").exists():
        raise RuntimeError("Do not audit an unfenced live source")
    fence(path)
    result = path / "readbacks" / uuid.uuid4().hex
    result.mkdir(parents=True)
    relative = path.relative_to(RESULTS)
    arguments = [
        "--mode=verify",
        "--backend=" + CONFIG["system"],
        "--fixture=/results/" + str(relative / "fixture.json"),
        "--output=/results/" + str(relative / "data"),
        "--report=/results/" + str(result.relative_to(RESULTS) / "readback.json"),
    ]
    job = workload_job("verify-" + uuid.uuid4().hex[:16], arguments)
    finish_job(job, result / "oracle.log")
    value = json.loads((result / "readback.json").read_text())
    if not value.get("common_projection_passed"):
        raise RuntimeError("Independent native oracle failed: " + str(result))
    return result


def claim_identities():
    return {
        claim["metadata"]["name"]: {
            "uid": claim["metadata"]["uid"],
            "volume": claim["spec"].get("volumeName"),
            "phase": claim.get("status", {}).get("phase"),
        }
        for claim in json.loads(kubectl("get", "pvc", "--output=json").stdout)["items"]
    }


def source_proof(path):
    job = workload_job(
        "manifest-" + uuid.uuid4().hex[:16],
        ["--mode=manifest"],
        read_only_evidence=True,
    )
    finish_job(job, path / "manifest.log")
    actual = {}
    for line in (path / "manifest.log").read_text().splitlines():
        columns = line.split()
        if len(columns) == 2 and re.fullmatch("[0-9a-f]{64}", columns[0]):
            actual[columns[1]] = columns[0]
    source = Path(os.environ["INCIDENT_LAB_DIR"]) / "incident-workload"
    expected = {
        p.name: hashlib.sha256(p.read_bytes()).hexdigest()
        for p in [*source.glob("*.go"), source / "go.mod", source / "go.sum"]
    }
    if actual != expected:
        raise RuntimeError(
            "Loaded Kubernetes workload image differs from current source"
        )
    save(path / "source.json", expected)


def storage_snapshot(path):
    claims = claim_identities()
    if not claims or any(c["phase"] != "Bound" for c in claims.values()):
        raise RuntimeError("Expected bound example-owned persistent storage")
    result = {
        "claims": claims,
        "volumes": {},
        "scope": "Read-only native PVC allocation; emptyDir/cache only where kubelet reports them",
    }
    for name, claim in claims.items():
        pv = json.loads(kubectl("get", "pv", claim["volume"], "--output=json").stdout)
        if pv["spec"]["claimRef"]["uid"] != claim["uid"]:
            raise RuntimeError("Persistent-volume claim binding differs")
        job = workload_job(
            "storage-" + uuid.uuid4().hex[:16],
            ["--mode=disk"],
            cpu="0.1",
            memory="64Mi",
            run_uid=0,
            read_only_evidence=True,
            capabilities=["DAC_READ_SEARCH"],
            extra_volumes=[
                {
                    "name": "data",
                    "persistentVolumeClaim": {"claimName": name, "readOnly": True},
                }
            ],
            extra_mounts=[{"name": "data", "mountPath": "/data", "readOnly": True}],
        )
        log = path / (name + ".log")
        finish_job(job, log)
        rows = [
            json.loads(line)
            for line in log.read_text().splitlines()
            if line.startswith("{")
        ]
        snapshot = [row for row in rows if row.get("event") == "data-volume-snapshot"]
        if len(snapshot) != 1:
            raise RuntimeError("Missing native volume measurement")
        result["volumes"][name] = snapshot[0]
    native = CONFIG.get("native_storage_metrics")
    if native:
        response = kubectl(
            "exec",
            "statefulset/" + native["statefulset"],
            "--container",
            native["container"],
            "--",
            "clickhouse-client",
            "--user",
            native["user"],
            "--password",
            native["password"],
            "--output_format_json_quote_64bit_integers=0",
            "--query",
            (ROOT / native["sql"]).read_text(),
        )
        tables = [
            json.loads(line) for line in response.stdout.splitlines() if line.strip()
        ]
        for table in tables:
            table["uncompressed_to_compressed_ratio"] = (
                table["uncompressed_bytes"] / table["compressed_bytes"]
                if table["compressed_bytes"]
                else None
            )
        result["native_merge_tree_parts"] = {
            "tables": tables,
            "scope": "Active native MergeTree parts in selected example tables across all runs/self telemetry; excludes queues, metadata databases, WAL and temporary files. Not a whole-platform or source-input compression ratio.",
        }
    summary = json.loads(
        kubectl(
            "get",
            "--raw",
            "/api/v1/nodes/" + CLUSTER + "-control-plane/proxy/stats/summary",
        ).stdout
    )
    result["kubelet_volumes"] = [
        {
            "pod": p["podRef"]["name"],
            "pod_uid": p["podRef"]["uid"],
            "volume": p.get("volume", []),
        }
        for p in summary.get("pods", [])
        if p["podRef"]["namespace"] == CONFIG["namespace"]
    ]
    save(path / "storage.json", result)
