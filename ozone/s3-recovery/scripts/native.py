"""Interpret Ozone's native membership and replica observations; no RPC shim."""


def om_roles(document):
    return {node: info for entry in document for node, info in entry.items()}


def replica_id(replica):
    return replica["datanodeDetails"]["id"]["uuid"]


def healthy_closed_replicas(info, nodes):
    alive = {
        node["id"]
        for node in nodes
        if node["healthState"] == "HEALTHY" and node["opState"] == "IN_SERVICE"
    }
    replicas = [
        replica
        for replica in info["replicas"]
        if replica_id(replica) in alive and replica["state"] == "CLOSED"
    ]
    ids = [replica_id(replica) for replica in replicas]
    if len(set(ids)) != len(ids):
        raise ValueError("Duplicate native replica identity")
    return replicas


def closed_replica_proof(info, nodes):
    replicas = healthy_closed_replicas(info, nodes)
    sequences = {replica["sequenceId"] for replica in replicas}
    sizes = {replica["bytesUsed"] for replica in replicas}
    counts = {replica["keyCount"] for replica in replicas}
    stable = (
        info["containerInfo"]["state"] == "CLOSED"
        and len(replicas) == 3
        and len(sequences) == len(sizes) == len(counts) == 1
    )
    return {
        "stable": stable,
        "container_id": info["containerInfo"]["containerID"],
        "healthy_closed_ids": sorted(replica_id(replica) for replica in replicas),
        "sequences": sorted(sequences),
        "bytes_per_copy": sorted(sizes),
        "blocks_per_copy": sorted(counts),
        "scope": "Native per-copy reported state/sequence/size plus separate S3 body oracle; not independent per-copy byte hashing",
    }


def replica_verification_summary(document, expected_keys):
    keys = document["keys"]
    names = [key["name"] for key in keys]
    failures = []
    for key in keys:
        if not key["pass"] or not key["blocks"]:
            failures.append(key["name"])
        for block in key["blocks"]:
            replicas = block["replicas"]
            if len({r["datanode"]["uuid"] for r in replicas}) != 3:
                failures.append(key["name"])
            for replica in replicas:
                checks = replica["checks"]
                if {c["type"] for c in checks} != {
                    "checksum",
                    "blockExistence",
                    "containerState",
                } or not all(c["completed"] and c["pass"] for c in checks):
                    failures.append(key["name"])
    failed = sorted(set(failures))
    passed = (
        document["pass"]
        and not failed
        and len(set(names)) == len(names)
        and set(names) == set(expected_keys)
    )
    return {
        "passed": passed,
        "keys_checked": len(names),
        "keys_failed": len(failed),
        "failed_key_sample": failed[:5],
        "expected_keys": len(expected_keys),
        "scope": "Native checksum, block-existence and container-state checks on three reported replicas per block; independent logical-body SHA oracle remains separate",
    }
