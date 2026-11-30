"""Capture native backend identity and ask the source-bound admission checker."""

import json
from lab import CONFIG, CLUSTER, ROOT, kubectl
from evidence_check import check


def backend_pod():
    pods = json.loads(
        kubectl(
            "get", "pods", "--selector", CONFIG["fault_selector"], "--output=json"
        ).stdout
    )["items"]
    result = check(
        ROOT, "backend", pods=pods, cluster=CLUSTER, container=CONFIG["fault_container"]
    )
    if result is None:
        raise RuntimeError("Native target is not ready before fault")
    return result["pod"], result["status"], result["cid"]


def live_ready(path):
    return check(ROOT, "live-ready", case=str(path.absolute()))
