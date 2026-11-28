"""Preserve failed cases and require current readback before owned teardown."""

import hashlib
import json
import subprocess

from lab import ROOT, ROLES, ACTORS, PROJECT, DOCKER, command, owned, save
from telemetry import case_paths, verify


def witnesses():
    return {
        str(p.relative_to(ROOT)): hashlib.sha256(p.read_bytes()).hexdigest()
        for pattern in [
            "fixture.json",
            "case.json",
            "requests.jsonl",
            "fenced.json",
            "status.json",
        ]
        for p in sorted((ROOT / "results/cases").rglob(pattern))
    }


def stop(preserve=False):
    if command("ps", "--quiet", *ACTORS).stdout.strip():
        raise RuntimeError("Live actors prevent stopping storage")
    if not preserve:
        for fixture in case_paths():
            status = fixture.parent / "status.json"
            if not status.exists() or not json.loads(status.read_text()).get("passed"):
                raise RuntimeError(
                    "Failed/incomplete case blocks teardown; preserve original data"
                )
        for fixture in case_paths():
            verify(fixture)
    before = {role: owned(role) for role in ROLES}
    command("stop", *ROLES)
    after = {role: owned(role) for role in ROLES}
    if any(row["State"]["Running"] for row in after.values()):
        raise RuntimeError("Native services did not stop")
    save(
        ROOT
        / "results"
        / ("preserved-stop.json" if preserve else "verified-down.json"),
        {
            "verified_for_destruction": not preserve,
            "containers": {role: row["Id"] for role, row in before.items()},
            "witnesses": witnesses(),
        },
    )


def destroy():
    receipt = ROOT / "results/verified-down.json"
    if not receipt.exists():
        raise RuntimeError(
            "Destruction requires verified telemetry reconciliation; preserve data"
        )
    proof = json.loads(receipt.read_text())
    if not proof["verified_for_destruction"] or proof["witnesses"] != witnesses():
        raise RuntimeError("Stale teardown receipt")
    if command("ps", "--quiet", *ACTORS).stdout.strip():
        raise RuntimeError("Live actors prevent destruction")
    for role in ROLES:
        row = owned(role)
        if row["Id"] != proof["containers"][role] or row["State"]["Running"]:
            raise RuntimeError("Changed/running backend prevents destruction")
        for mount in row["Mounts"]:
            if mount["Type"] != "volume":
                continue
            volume = json.loads(
                subprocess.check_output(
                    [*DOCKER, "volume", "inspect", mount["Name"]], text=True
                )
            )[0]
            if volume.get("Labels", {}).get("com.docker.compose.project") != PROJECT:
                raise RuntimeError("Foreign volume prevents destruction")
    command("down", "--volumes")
