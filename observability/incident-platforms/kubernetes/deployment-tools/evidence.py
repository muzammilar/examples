"""Frozen source histories, native readback and persistent-volume evidence."""

import json
from pathlib import Path
import uuid
from lab import CONFIG, CLUSTER, ROOT, RESULTS, kubectl, node, save
from jobs import workload_job, finish_job
from evidence_check import check, preflight


def cases():
    return [Path(path) for path in check(ROOT, "cases", generation=node()["Id"])]


def case_metadata(path):
    return check(
        ROOT,
        "case",
        case=str(path.absolute()),
        system=CONFIG["system"],
        generation=node()["Id"],
    )


def fence(path):
    receipt = check(ROOT, "fence", case=str(path.absolute()))
    target = path / "data/fenced.json"
    if not target.exists():
        save(target, receipt)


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
    return check(
        ROOT, "claims", pvc=json.loads(kubectl("get", "pvc", "--output=json").stdout)
    )


def source_proof(path):
    preflight(ROOT)
    job = workload_job(
        "manifest-" + uuid.uuid4().hex[:16],
        ["--mode=manifest"],
        read_only_evidence=True,
    )
    finish_job(job, path / "manifest.log")
    save(
        path / "source.json",
        check(ROOT, "source", manifest=str((path / "manifest.log").absolute())),
    )


def storage_snapshot(path):
    claims = claim_identities()
    if not claims or any(c["phase"] != "Bound" for c in claims.values()):
        raise RuntimeError("Expected bound example-owned persistent storage")
    logs = {}
    for name, claim in claims.items():
        pv = json.loads(kubectl("get", "pv", claim["volume"], "--output=json").stdout)
        check(ROOT, "binding", claim=claim, pv=pv)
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
        logs[name] = str(log.absolute())
    native = CONFIG.get("native_storage_metrics")
    native_rows = None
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
        native_rows = response.stdout
    summary = json.loads(
        kubectl(
            "get",
            "--raw",
            "/api/v1/nodes/" + CLUSTER + "-control-plane/proxy/stats/summary",
        ).stdout
    )
    result = check(
        ROOT,
        "storage",
        claims=claims,
        logs=logs,
        native=native_rows,
        summary=summary,
        namespace=CONFIG["namespace"],
    )
    save(path / "storage.json", result)
