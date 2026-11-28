"""Discover MongoDB roles natively; only the lab's three members are eligible."""

import json

from lab import command, owned

MEMBERS = {"mongo1:27017", "mongo2:27017", "mongo3:27017"}


def primary(status):
    if (
        status.get("set") != "lab"
        or len(status.get("members", [])) != 3
        or {m.get("name") for m in status["members"]} != MEMBERS
    ):
        raise RuntimeError("Unexpected metadata replica-set membership")
    active = [
        m["name"].split(":", 1)[0]
        for m in status["members"]
        if m.get("health") == 1 and m.get("stateStr") == "PRIMARY"
    ]
    if len(active) > 1:
        raise RuntimeError("Multiple metadata primaries reported")
    return active[0] if active else None


def replica_status(exclude=None):
    seed = next(
        role
        for role in ["mongo1", "mongo2", "mongo3"]
        if role != exclude and owned(role)["State"]["Running"]
    )
    response = command(
        "exec",
        "-T",
        seed,
        "mongosh",
        "--quiet",
        "--eval",
        "JSON.stringify(rs.status())",
    )
    value = json.loads(response.stdout)
    primary(value)
    return value
