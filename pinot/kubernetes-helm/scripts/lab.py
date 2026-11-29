"""Make dispatch and verified teardown of only this Pinot kind cluster."""

import os
import sys
from pods import RESULTS, owner, kube, workload
from deployment import build, kind_up, up
from teardown import INTENT, down, kind_down, prepare_next_cluster


def main():
    action = sys.argv[1]
    if action in ("up", "benchmark", "failover") and (RESULTS / INTENT).exists():
        raise RuntimeError("Finish pending teardown before creating new workload state")
    if action == "build":
        build()
    elif action == "kind-up":
        prepare_next_cluster()
        kind_up()
    elif action == "up":
        up()
        workload("health")
        from scenarios import trial, verify_all

        if (RESULTS / "control-case").exists():
            verify_all()
        else:
            if list((RESULTS / "cases").glob("*/fixture.json")):
                raise RuntimeError(
                    "Existing unreceipted control corpus; inspect before retrying setup"
                )
            name = trial("healthy", 10000, 128)
            (RESULTS / "control-case").write_text(name)
    elif action in ("benchmark", "failover"):
        from scenarios import benchmark, trial, verify_all

        if action == "benchmark":
            benchmark()
        else:
            verify_all()
            trial("worker-loss", int(os.environ.get("ROWS", "100000")), 128)
    elif action == "test":
        owner()
        from scenarios import verify_all

        verify_all()
    elif action == "down":
        down()
    elif action == "kind-down":
        kind_down()
    elif action == "status":
        owner()
        kube("get", "pods,pvc", "-o", "wide")
    else:
        raise ValueError(action)


if __name__ == "__main__":
    lock = RESULTS / "controller-lock"
    lock.mkdir()
    try:
        main()
    finally:
        lock.rmdir()
