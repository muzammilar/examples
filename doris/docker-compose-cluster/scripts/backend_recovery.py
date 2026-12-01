"""Characterize bounded fresh-read recovery, retaining every failed attempt."""

import datetime
import json
from pathlib import Path
import subprocess
import time

from resource_evidence import ROOT, ResourceEvidence

COMPOSE = ["docker", "compose", "--project-name", "doris-replicated-orders"]
BACKEND = "doris-replicated-orders-be1-1"


def inspect_backend(identifier):
    (snapshot,) = json.loads(
        subprocess.check_output(
            ["docker", "container", "inspect", identifier], text=True, timeout=30
        )
    )
    return snapshot


def main():
    checker = ResourceEvidence()
    if Path.cwd() != ROOT:
        raise RuntimeError("Run backend recovery from its owned Compose directory")
    run = Path("results") / f"backend-recovery-{time.time_ns()}"
    run.mkdir(parents=True)
    started = time.monotonic()
    errors = 0
    result = None
    selected = inspect_backend(BACKEND)
    outage = {"root": str(ROOT), "selected": selected}
    checker.check_observation("backend-outage", outage)
    subprocess.run([*COMPOSE, "run", "--rm", "orders", "verify"], check=True)
    current = inspect_backend(selected["Id"])
    if current["Id"] != selected["Id"] or (
        current["State"]["StartedAt"] != selected["State"]["StartedAt"]
    ):
        raise RuntimeError("Backend changed before the fault; preserve evidence")
    selected = current
    outage["selected"] = selected
    (run / "backend-inspect-before-kill.json").write_text(
        json.dumps(selected, indent=2) + "\n"
    )
    checker.check_observation("backend-outage", outage)
    try:
        subprocess.run(
            ["docker", "kill", "--signal", "SIGKILL", selected["Id"]],
            check=True,
            timeout=30,
        )
        killed = inspect_backend(selected["Id"])
        (run / "killed-state.json").write_text(
            json.dumps(killed["State"], indent=2) + "\n"
        )
        (run / "backend-inspect-after-kill.json").write_text(
            json.dumps(killed, indent=2) + "\n"
        )
        outage["killed"] = killed
        checker.check_observation("backend-outage", outage)
        fault_at = time.monotonic()
        deadline = fault_at + 90
        with (run / "read-attempts.jsonl").open("x") as history:
            while time.monotonic() < deadline:
                name = f"doris-replicated-orders-read-{time.time_ns()}"
                attempt_at = time.monotonic()
                child = subprocess.Popen(
                    [*COMPOSE, "run", "--rm", "--name", name, "orders", "verify"],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )
                try:
                    out, err = child.communicate(
                        timeout=max(0.1, deadline - time.monotonic())
                    )
                    code = child.returncode
                except subprocess.TimeoutExpired:
                    subprocess.run(
                        ["docker", "stop", "--time", "5", name],
                        check=False,
                        capture_output=True,
                    )
                    out, err = child.communicate(timeout=10)
                    code = -1
                    err += "\nExternal 90-second phase deadline expired."
                completed_at = time.monotonic()
                record = {
                    "utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
                    "elapsed_since_fault_s": completed_at - fault_at,
                    "duration_s": completed_at - attempt_at,
                    "code": code,
                    "stdout": out,
                    "stderr": err,
                }
                history.write(json.dumps(record) + "\n")
                history.flush()
                result = checker.check_observation("outage-attempt", record)
                if result is not None:
                    break
                errors += 1
                time.sleep(min(1, max(0, deadline - time.monotonic())))
        if result is None:
            raise RuntimeError(
                f"No exact fresh read within 90 seconds; evidence: {run}"
            )
        after = inspect_backend(killed["Id"])
        (run / "backend-inspect-after-read.json").write_text(
            json.dumps(after, indent=2) + "\n"
        )
        checker.check_observation("backend-outage", outage | {"after": after})
        receipt = {
            "errors_before_recovery": errors,
            "fresh_read_recovery_s": time.monotonic() - fault_at,
            "successful_read": result,
            "backend_still_down": True,
            "phase_budget_s": 90,
            "evidence": str(run),
        }
        (run / "outage-receipt.json").write_text(json.dumps(receipt, indent=2) + "\n")
        print(json.dumps(receipt))
    finally:
        subprocess.run([*COMPOSE, "up", "--no-deps", "-d", "--wait", "be1"], check=True)
    subprocess.run(["make", "up"], check=True)
    subprocess.run(["make", "verify-replicas"], check=True)
    subprocess.run(["make", "topology"], check=True)
    (run / "completed.json").write_text(
        json.dumps(
            {
                "complete": True,
                "elapsed_s": time.monotonic() - started,
                "all_replica_readbacks": "passed",
                "native_topology": "passed",
            },
            indent=2,
        )
        + "\n"
    )


if __name__ == "__main__":
    main()
