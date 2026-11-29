"""Ozone diagnostics: example-owned local lab."""

import json
import subprocess
import time
from compose_lab import (
    PROJECT,
    RESULTS,
    ROLES,
    admin,
    command,
    compose,
    inspect,
    no_actors,
    owner,
    save,
    workload,
)
from evidence import reconcile_unacknowledged, verify_all
from topology import wait_om_roles
from native import om_roles, replica_verification_summary


def reconfigure_before_input():
    receipts = owner()
    no_actors()
    directories = sorted((RESULTS / "cases").glob("*/writer.jsonl"))
    for journal in directories:
        reconcile_unacknowledged(journal.parent)
    before = {
        role: {"id": cid, "mounts": inspect(cid)["Mounts"]}
        for role, cid in receipts.items()
    }
    save(RESULTS / f"before-config-rollout-{time.time_ns()}.json", before)
    compose("stop", *ROLES)
    compose("up", "--detach", *ROLES)
    after = {
        role: compose("ps", "--all", "--quiet", role, capture=True).stdout.strip()
        for role in ["init-storage", *ROLES]
    }
    for role, cid in after.items():
        old = {
            m["Name"]
            for m in before[role]["mounts"]
            if m["Type"] == "volume" and m["Destination"] == "/data"
        }
        new = {
            m["Name"]
            for m in inspect(cid)["Mounts"]
            if m["Type"] == "volume" and m["Destination"] == "/data"
        }
        if old != new:
            raise RuntimeError(
                "Configuration rollout changed persistent data-volume identity"
            )
    save(RESULTS / f"after-config-rollout-{time.time_ns()}.json", after)
    (RESULTS / "ownership.json").write_text(json.dumps(after, indent=2) + "\n")
    owner()


def recover_direct_memory():
    receipts = owner()
    no_actors()
    for journal in sorted((RESULTS / "cases").glob("*/writer.jsonl")):
        reconcile_unacknowledged(journal.parent)
    for role in ("dn1", "dn2", "dn3", "dn4"):
        before = inspect(receipts[role])
        volumes = {m["Name"] for m in before["Mounts"] if m["Type"] == "volume"}
        compose("up", "--detach", "--no-deps", role)
        cid = compose("ps", "--all", "--quiet", role, capture=True).stdout.strip()
        after = inspect(cid)
        if volumes != {m["Name"] for m in after["Mounts"] if m["Type"] == "volume"}:
            raise RuntimeError("Rolling recovery changed persistent volume identity")
        receipts[role] = cid
        (RESULTS / "ownership.json").write_text(json.dumps(receipts, indent=2) + "\n")
        deadline = time.monotonic() + 120
        while True:
            nodes = json.loads(admin("admin", "datanode", "list", "--json"))
            current_ip = after["NetworkSettings"]["Networks"][PROJECT + "_lab"][
                "IPAddress"
            ]
            if any(
                n["ipAddress"] == current_ip and n["healthState"] == "HEALTHY"
                for n in nodes
            ):
                break
            if time.monotonic() > deadline:
                raise TimeoutError("Reconfigured DataNode did not rejoin")
            time.sleep(2)
        for journal in sorted((RESULTS / "cases").glob("*/writer.jsonl")):
            reconcile_unacknowledged(journal.parent)
        save(
            RESULTS / f"direct-memory-recovery-{role}-{time.time_ns()}.json",
            {
                "role": role,
                "old_id": before["Id"],
                "new_id": cid,
                "volumes": sorted(volumes),
                "state": after["State"],
            },
        )
    owner()


def replica_check():
    owner()
    no_actors()
    visible = json.loads(
        admin("sh", "key", "list", "--length", "10000", "/s3v/ozone-lab")
    )
    bucket = json.loads(admin("sh", "bucket", "info", "/s3v/ozone-lab"))
    expected = {key["name"] for key in visible}
    if len(expected) != bucket["usedNamespace"]:
        raise RuntimeError(
            "Native namespace inventory incomplete; refuse a partial replica check"
        )
    text = admin(
        "debug",
        "replicas",
        "verify",
        "--all-results",
        "--checksums",
        "--block-existence",
        "--container-state",
        "--container-cache-size",
        "64",
        "--type",
        "RATIS",
        "--replication",
        "THREE",
        "--service-id",
        "scmservice",
        "o3://omservice/s3v/ozone-lab",
    )
    document = json.loads(text)
    run = time.time_ns()
    save(RESULTS / f"replica-verification-{run}.json", document)
    summary = replica_verification_summary(document, expected)
    save(RESULTS / f"replica-summary-{run}.json", summary)
    print(json.dumps(summary))
    if not summary["passed"]:
        raise RuntimeError(
            "Native replica document failed despite a successful CLI exit; preserve result"
        )


def rolling_restart_metadata():
    owner()
    no_actors()
    verify_all()
    roles = om_roles(
        json.loads(admin("admin", "om", "roles", "--service-id", "omservice", "--json"))
    )
    leaders = [role for role, value in roles.items() if value["serverRole"] == "LEADER"]
    if len(leaders) != 1:
        raise RuntimeError("No stable metadata leader before rolling restart")
    order = [role for role in ("om1", "om2", "om3") if role != leaders[0]] + leaders
    import threading

    stop = threading.Event()
    observations = []
    control = (RESULTS / "control-case").read_text().strip()

    def read_loop():
        while not stop.is_set():
            began = time.time_ns()
            try:
                workload("verify", control)
                observations.append(
                    {
                        "started_at_ns": began,
                        "ended_at_ns": time.time_ns(),
                        "passed": True,
                    }
                )
            except subprocess.CalledProcessError as error:
                observations.append(
                    {
                        "started_at_ns": began,
                        "ended_at_ns": time.time_ns(),
                        "passed": False,
                        "error": str(error),
                    }
                )
            stop.wait(0.5)

    thread = threading.Thread(target=read_loop)
    thread.start()
    events = []
    try:
        for role in order:
            cid = owner()[role]
            before = inspect(cid)
            command(["docker", "restart", "--time", "20", cid], capture=True)
            directory = RESULTS / "cases" / control
            proof = wait_om_roles(directory)
            events.append(
                {
                    "role": role,
                    "container_id": cid,
                    "previous_started_at": before["State"]["StartedAt"],
                    "new_started_at": inspect(cid)["State"]["StartedAt"],
                    "membership": proof,
                }
            )
    finally:
        stop.set()
        thread.join(timeout=60)
        save(
            RESULTS / f"metadata-rolling-restart-{time.time_ns()}.json",
            {
                "scope": "Supported retained-state OM restart, under repeated fresh read-only SHA verification; no data rewrite/repair and no live-writer claim",
                "events": events,
                "read_probes": observations,
            },
        )
    if (
        thread.is_alive()
        or not observations
        or not all(row["passed"] for row in observations)
    ):
        raise RuntimeError("Rolling metadata restart read probes did not all pass")
    verify_all()
