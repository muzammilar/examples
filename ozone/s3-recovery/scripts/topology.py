"""Ozone topology: example-owned local lab."""

import json
import time
from compose_lab import PROJECT, RESULTS, admin, inspect, owner, save
from native import closed_replica_proof, om_roles


def wait_om_roles(directory, excluded=None):
    deadline = time.monotonic() + 120
    while True:
        raw = json.loads(
            admin("admin", "om", "roles", "--service-id", "omservice", "--json")
        )
        roles = om_roles(raw)
        leaders = [
            role
            for role, value in roles.items()
            if role != excluded and value["serverRole"] == "LEADER"
        ]
        valid = len(leaders) == 1
        if excluded is None:
            valid = (
                valid
                and len(roles) == 3
                and all(
                    value["serverRole"] in ("LEADER", "FOLLOWER")
                    for value in roles.values()
                )
            )
        if valid:
            proof = {"leader": leaders[0], "roles": roles, "at_ns": time.time_ns()}
            save(directory / f"om-roles-{time.time_ns()}.json", proof)
            return proof
        if time.monotonic() > deadline:
            raise TimeoutError("Native OM role agreement did not converge")
        time.sleep(2)


def container_snapshot(container_id):
    return json.loads(admin("admin", "container", "info", str(container_id), "--json"))


def wait_closed_copies(directory, container_id, excluded=None):
    deadline = time.monotonic() + 180
    while True:
        info = container_snapshot(container_id)
        nodes = json.loads(admin("admin", "datanode", "list", "--json"))
        proof = closed_replica_proof(info, nodes)
        save(
            directory / f"container-observation-{time.time_ns()}.json",
            {"container": info, "nodes": nodes, "summary": proof},
        )
        if excluded:
            dead = any(
                node["id"] == excluded and node["healthState"] == "DEAD"
                for node in nodes
            )
            valid = (
                proof["stable"] and excluded not in proof["healthy_closed_ids"] and dead
            )
        else:
            valid = (
                proof["stable"]
                and len(
                    [
                        node
                        for node in nodes
                        if node["healthState"] == "HEALTHY"
                        and node["opState"] == "IN_SERVICE"
                    ]
                )
                == 4
            )
        if valid:
            proof["at_ns"] = time.time_ns()
            return proof
        if time.monotonic() > deadline:
            raise TimeoutError("Native three healthy closed copies did not converge")
        time.sleep(3)


def protected_container():
    control = (RESULTS / "control-case").read_text().strip()
    key = f"cases/{control}/object-0000000000000000"
    details = json.loads(admin("sh", "key", "info", "/s3v/ozone-lab/" + key))
    container_id = details["ozoneKeyLocations"][0]["containerID"]
    if container_snapshot(container_id)["containerInfo"]["state"] != "CLOSED":
        admin("admin", "container", "close", str(container_id))
    directory = RESULTS / "cases" / control
    proof = wait_closed_copies(directory, container_id)
    return container_id, proof


def choose_datanode(run, container_id, before):
    current_key = f"/s3v/ozone-lab/cases/{run}/object-0000000000000000"
    details = json.loads(admin("sh", "key", "info", current_key))
    current_id = details["ozoneKeyLocations"][0]["containerID"]
    pipeline = container_snapshot(current_id)["pipeline"]["nodesInOrder"]
    active_ids = {node["id"]["uuid"] for node in pipeline}
    candidates = sorted(active_ids & set(before["healthy_closed_ids"]))
    if not candidates:
        raise RuntimeError(
            "No acknowledged-data holder also belongs to the live write pipeline"
        )
    target_id = candidates[0]
    nodes = json.loads(admin("admin", "datanode", "list", "--json"))
    target = next(node for node in nodes if node["id"] == target_id)
    for role, cid in owner().items():
        if (
            role.startswith("dn")
            and inspect(cid)["NetworkSettings"]["Networks"][PROJECT + "_lab"][
                "IPAddress"
            ]
            == target["ipAddress"]
        ):
            return (
                role,
                target_id,
                {
                    "protected_container": container_id,
                    "live_container": current_id,
                    "target_uuid": target_id,
                    "target_ip": target["ipAddress"],
                    "initial_copies": before,
                },
            )
    raise RuntimeError("Native target IP did not map to an owned DataNode")
