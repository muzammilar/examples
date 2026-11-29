"""Sample owned namespace usage through kubelet; no metrics-server dependency."""

import json
import os
from pathlib import Path
import signal
import shlex
import subprocess
import time
import sys

RESULTS = Path.cwd() / "results"
CLUSTER = os.environ["CLUSTER_NAME"]
NAMESPACE = os.environ.get("LAB_NAMESPACE", "slatedb-lab")
KUBE = shlex.split(os.environ["KUBECTL"])
if "--context" not in KUBE or KUBE[KUBE.index("--context") + 1] != "kind-" + CLUSTER:
    raise RuntimeError("Explicit owned kind context required")


def kube(*args, **kwargs):
    return subprocess.run([*KUBE, *args], text=True, check=True, **kwargs)


running = True


def stop(*_):
    global running
    running = False


signal.signal(signal.SIGTERM, stop)
path = RESULTS / f"resources-{sys.argv[1]}.jsonl"
with path.open("x") as file:
    while running:
        for node in os.environ.get(
            "MEASURE_NODES", CLUSTER + "-worker," + CLUSTER + "-worker2"
        ).split(","):
            try:
                full = json.loads(
                    kube(
                        "get",
                        "--raw",
                        f"/api/v1/nodes/{node}/proxy/stats/summary",
                        capture_output=True,
                        timeout=8,
                    ).stdout
                )
                row = {
                    "at_ns": time.time_ns(),
                    "node": node,
                    "pods": [
                        pod
                        for pod in full["pods"]
                        if pod["podRef"]["namespace"] == NAMESPACE
                    ],
                }
            except Exception as error:
                row = {"at_ns": time.time_ns(), "node": node, "error": str(error)}
            file.write(json.dumps(row) + "\n")
            file.flush()
        time.sleep(1)
