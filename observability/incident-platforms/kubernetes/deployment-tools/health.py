"""Native backend identity and live application visibility before faults."""

import json
import re
from lab import CONFIG, CLUSTER, kubectl


def backend_pod():
    pods = json.loads(
        kubectl(
            "get", "pods", "--selector", CONFIG["fault_selector"], "--output=json"
        ).stdout
    )["items"]
    if len(pods) != 1:
        raise RuntimeError("Expected exactly one owned backend fault target")
    pod = pods[0]
    if pod["spec"]["nodeName"] != CLUSTER + "-control-plane":
        raise RuntimeError("Fault target is on an unexpected node")
    status = next(
        s
        for s in pod["status"]["containerStatuses"]
        if s["name"] == CONFIG["fault_container"]
    )
    if not status.get("ready") or not status.get("state", {}).get("running"):
        raise RuntimeError("Native target is not ready before fault")
    cid = status["containerID"].removeprefix("containerd://")
    if not re.fullmatch("[0-9a-f]{64}", cid):
        raise RuntimeError("Unexpected native container identity")
    return pod, status, cid


def live_ready(path):
    file = path / "data/reader/reads.jsonl"
    if not file.exists():
        return False
    rows = [
        json.loads(line) for line in file.read_text().splitlines() if line.endswith("}")
    ]
    return all(
        any(
            r["signal"] == signal and r["kind"] == "recent" and r["result"] == "visible"
            for r in rows
        )
        for signal in ["metrics", "logs", "traces"]
    )
