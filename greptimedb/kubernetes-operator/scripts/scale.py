"""Scale through the operator only after native region migration/draining."""

import json
from pathlib import Path
import subprocess
import sys
import time

from live_observer import LiveObserver
from operator_state import region_state
from runtime import KUBE, kubectl, now, query, wait_baseline, wait_progress

root = Path("results")
mode = sys.argv[1]
if mode not in ("out", "in"):
    raise ValueError(mode)
case = "k8s-scale-" + mode + "-" + now().strftime("%Y%m%dT%H%M%S")


def active_peers():
    return region_state(
        "peers",
        pods=json.loads(kubectl("get", "pods", "-o", "json", capture=True))["items"],
        peers=query(
            "SELECT peer_id,peer_addr FROM information_schema.cluster_info WHERE peer_type='DATANODE'"
        ),
    )


def patch(count):
    kubectl(
        "patch",
        "greptimedbcluster",
        "telemetry",
        "--type",
        "merge",
        "-p",
        json.dumps({"spec": {"datanode": {"replicas": count}}}),
    )
    end = time.monotonic() + 300
    while time.monotonic() < end:
        pods = json.loads(kubectl("get", "pods", "-o", "json", capture=True))["items"]
        datanodes = [
            p
            for p in pods
            if any(
                "datanode" in c.get("command", []) + c.get("args", [])
                for c in p["spec"]["containers"]
            )
        ]
        ready = [
            p
            for p in datanodes
            if not p["metadata"].get("deletionTimestamp")
            and any(
                c["type"] == "Ready" and c["status"] == "True"
                for c in p["status"].get("conditions", [])
            )
        ]
        if len(datanodes) == count and len(ready) == count:
            return
        time.sleep(2)
    raise RuntimeError("operator replica transition timed out")


def migrate(region, source, target):
    query(f"ADMIN migrate_region({region},{source},{target},120)")
    end = time.monotonic() + 180
    while time.monotonic() < end:
        rows = query(
            f"SELECT peer_id,status FROM information_schema.region_peers WHERE region_id={region}"
        )
        if len(rows) == 1 and int(rows[0][0]) == target and rows[0][1] == "ALIVE":
            return
        time.sleep(1)
    raise RuntimeError("native region migration timed out")


def native_regions():
    return query(
        "SELECT table_name,region_id,peer_id,status FROM information_schema.region_peers"
    )


observer = LiveObserver(
    case,
    [*KUBE, "exec", "client", "--", "env", "FAULT_CASE=" + case, "client", "watch"],
    root,
)

log = (root / (case + "-load.log")).open("w")
load = subprocess.Popen(
    [*KUBE, "exec", "client", "--", "env", "FAULT_CASE=" + case, "client", "churn"],
    stdout=log,
    stderr=subprocess.STDOUT,
)
try:
    wait_progress(case, load)
    observer.progress()
    observer.mark("operation")
    begin = time.monotonic()
    if mode == "out":
        original = active_peers()
        if original is None or len(original) != 3:
            raise RuntimeError("expected three datanodes before scale-out")
        patch(5)
        end = time.monotonic() + 120
        while time.monotonic() < end:
            current = active_peers()
            if current is not None:
                added = region_state("added", original=original, current=current)
                if added is not None:
                    break
            time.sleep(2)
        else:
            raise RuntimeError("new datanode IDs not registered")
        peers = {"original": sorted(original), "added": added}
    else:
        peers = json.loads((root / "scale-plan.json").read_text())
        current = active_peers()
        if current is None:
            raise RuntimeError("native peer registration is incomplete")
    plan = region_state(
        "plan", direction=mode, peers=peers, current=current, regions=native_regions()
    )
    for region, source, target in plan["moves"]:
        migrate(region, source, target)
    remaining = current if mode == "out" else peers["original"]
    region_state(
        "complete",
        peers=remaining,
        expected=plan["expected_regions"],
        observed=native_regions(),
    )
    if mode == "out":
        (root / "scale-plan.json").write_text(json.dumps(peers) + "\n")
    else:
        patch(3)
    elapsed = time.monotonic() - begin
    wait_baseline()
    wait_progress(case, load, after=now())
    observer.mark("after")
    observer.progress()
    (root / ("stop-" + case)).touch()
    if load.wait(timeout=150) != 0:
        raise RuntimeError("producer failed")
    observations = observer.finish()
    kubectl(
        "exec", "client", "--", "env", "FAULT_CASE=" + case, "client", "verify-fault"
    )
    kubectl("exec", "client", "--", "client", "verify")
    active = active_peers()
    if active is None or set(active) != set(remaining):
        raise RuntimeError("native peer roster changed during scaling")
    regions = native_regions()
    placement = region_state(
        "complete", peers=remaining, expected=plan["expected_regions"], observed=regions
    )
    (root / (case + "-result.json")).write_text(
        json.dumps(
            {
                "migration_seconds": elapsed,
                "observations": observations,
                "regions": regions,
                "region_moves": plan["moves"],
                "placement": placement,
                "reconciliation": json.loads(
                    (root / ("fault-" + case + "-reconciliation.json")).read_text()
                ),
            },
            indent=2,
        )
        + "\n"
    )
finally:
    observer.close()
    if load.poll() is None:
        (root / ("stop-" + case)).touch()
        try:
            load.wait(timeout=150)
        except subprocess.TimeoutExpired:
            load.terminate()
            load.wait(timeout=20)
    log.close()
