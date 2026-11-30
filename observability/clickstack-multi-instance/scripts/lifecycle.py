"""Preserve failed cases and require current readback before owned teardown."""

import json
import subprocess

from lab import ROOT, ROLES, ACTORS, PROJECT, DOCKER, command, owned, save
from telemetry import case_paths, verify
from case_gate import check as case_check, preflight as case_preflight


def stop(preserve=False):
    case_preflight()
    if command("ps", "--quiet", *ACTORS).stdout.strip():
        raise RuntimeError("Live actors prevent stopping storage")
    if not preserve:
        case_check(ROOT, "stop")
        for fixture in case_paths():
            verify(fixture)
    before = {role: owned(role) for role in ROLES}
    if not preserve:
        case_check(ROOT, "stop")
    command("stop", *ROLES)
    after = {role: owned(role) for role in ROLES}
    receipt = case_check(
        ROOT, "stop-result", before=before, after=after, preserve=preserve
    )
    save(
        ROOT
        / "results"
        / ("preserved-stop.json" if preserve else "verified-down.json"),
        receipt,
    )


def destroy():
    receipt = ROOT / "results/verified-down.json"
    case_preflight()
    if not receipt.exists():
        case_check(ROOT, "destroy", current={})
    if command("ps", "--quiet", *ACTORS).stdout.strip():
        raise RuntimeError("Live actors prevent destruction")
    current = {role: owned(role) for role in ROLES}
    case_check(ROOT, "destroy", current=current)
    for role, row in current.items():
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
    case_check(ROOT, "destroy", current={role: owned(role) for role in ROLES})
    command("down", "--volumes")
