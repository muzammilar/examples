"""Verified teardown and explicit retirement of this example's data generations."""

import json
import subprocess
import uuid

from lab import ROOT, PROJECT, BACKENDS, command, save, running_actors
import witness_gate


def inventory():
    return witness_gate.run("witness-inventory", root=ROOT)


def retired_cases():
    return inventory()["retired"].keys()


def remove(audit):
    if running_actors():
        raise RuntimeError("A workload actor is still running")
    audit()
    command("stop", *[role for roles in BACKENDS.values() for role in roles])
    plan = json.loads((ROOT / "results/plan.json").read_text())
    plan["state"] = "removed"
    save(ROOT / "results/plan.json", plan)
    witness = inventory()
    save(
        ROOT / "results/verified-down.json",
        {
            "verified": True,
            "witnesses": witness["witnesses"],
            "cases": witness["cases"],
            "scope": "Acknowledged input/readback verified before stopping backend containers; owned volumes retained until docker-down",
        },
    )


def destroy():
    receipt_path = ROOT / "results/verified-down.json"
    evidence = witness_gate.run("teardown-admission", root=ROOT)
    if command("ps", "--quiet", "--status", "running").stdout.strip():
        raise RuntimeError("Owned services restarted after the verified stop; run make down")
    tag = "obs-greptime-victoria-single-workload:local"
    image = subprocess.check_output(
        ["docker", "image", "inspect", "--format", "{{.Id}}", tag], text=True
    ).strip()
    command(
        "--profile",
        "greptime",
        "--profile",
        "victoria",
        "--profile",
        "tools",
        "down",
        "--volumes",
        "--remove-orphans",
    )
    for kind in ["container", "volume", "network"]:
        remaining = subprocess.check_output(
            [
                "docker",
                kind,
                "ls",
                "--quiet",
                "--filter",
                "label=com.docker.compose.project=" + PROJECT,
            ],
            text=True,
        )
        if remaining.strip():
            raise RuntimeError("Owned resources remain: " + kind)
    used = subprocess.check_output(
        ["docker", "ps", "--all", "--quiet", "--filter", "ancestor=" + image], text=True
    )
    if used.strip():
        raise RuntimeError("A container still uses the owned workload image")
    subprocess.run(["docker", "image", "rm", tag], check=True, capture_output=True)
    archive = ROOT / "results/teardowns" / uuid.uuid4().hex
    archive.mkdir(parents=True)
    evidence["owned_resources_absent"] = True
    evidence["removed_workload_image_id"] = image
    save(archive / "status.json", evidence)
    registry_path = ROOT / "results/retired-cases.json"
    registry = json.loads(registry_path.read_text()) if registry_path.exists() else {}
    for case in evidence["cases"]:
        registry[case] = str((archive / "status.json").relative_to(ROOT))
    save(registry_path, registry)
    (ROOT / "results/plan.json").rename(archive / "plan.json")
    receipt_path.rename(archive / "verified-down.json")
