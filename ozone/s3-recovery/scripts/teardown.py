"""Verified, resumable teardown of this example's receipts and resources."""

import json
import time
from compose_lab import (
    RESULTS,
    PROJECT,
    command,
    compose,
    inspect,
    no_actors,
    owner,
    save,
)
from evidence import source_digest, verify_all


def assert_removed(volumes):
    remaining = set(
        command(
            ["docker", "volume", "ls", "--format", "{{.Name}}"], capture=True
        ).stdout.splitlines()
    )
    if set(volumes) & remaining:
        raise RuntimeError("Owned volumes remain after teardown")
    for resource in ("container", "volume", "network"):
        args = [
            "docker",
            resource,
            "ls",
            "--filter",
            f"label=com.docker.compose.project={PROJECT}",
            "--quiet",
        ]
        if resource == "container":
            args.append("--all")
        if command(args, capture=True).stdout.strip():
            raise RuntimeError(f"Owned {resource} resources remain after teardown")


def destroy_infrastructure():
    pending = RESULTS / "teardown-pending.json"
    if pending.exists():
        receipt = json.loads(pending.read_text())
    else:
        receipts = owner()
        no_actors()
        proof = verify_all()
        if proof != (RESULTS / "verified-teardown").read_text():
            raise RuntimeError("Source witnesses changed after verified teardown")
        volumes = {
            mount["Name"]
            for cid in receipts.values()
            for mount in inspect(cid)["Mounts"]
            if mount["Type"] == "volume"
        }
        images = {"ozone-object-workload:local"}
        for role in ("writer", "live-reader", "verifier"):
            ids = command(
                [
                    "docker",
                    "ps",
                    "--all",
                    "--filter",
                    f"label=com.docker.compose.project={PROJECT}",
                    "--filter",
                    f"label=com.docker.compose.service={role}",
                    "--quiet",
                ],
                capture=True,
            ).stdout.splitlines()
            images.update(inspect(cid)["Image"] for cid in ids)
        receipt = {
            "project": PROJECT,
            "volumes": sorted(volumes),
            "workload_images": sorted(images),
            "source_proof": proof,
        }
        save(pending, receipt)
    if receipt["project"] != PROJECT or source_digest() != receipt["source_proof"]:
        raise RuntimeError("Teardown receipt or source history differs")
    # Compose down is repeatable, including after a partially completed teardown.
    compose("--profile", "tools", "down", "--volumes", "--remove-orphans")
    assert_removed(receipt["volumes"])
    for image in receipt["workload_images"]:
        found = command(
            ["docker", "image", "inspect", image], capture=True, check=False
        )
        if found.returncode:
            # Successful removal of the current image may also collect an older
            # untagged image. Absence is already the desired cleanup state.
            if "No such image" not in found.stderr:
                found.check_returncode()
            continue
        command(["docker", "image", "rm", image])
    retired = RESULTS / "retired" / str(time.time_ns())
    retired.mkdir(parents=True)
    for name in (
        "cases",
        "ownership.json",
        "control-case",
        "verified-teardown",
        "teardown-pending.json",
    ):
        (RESULTS / name).rename(retired / name)
    save(
        retired / "cleanup-complete.json",
        {
            "passed": True,
            "source_proof": receipt["source_proof"],
            "resources_absent": [
                "containers",
                "networks",
                "volumes",
                "workload images",
            ],
        },
    )
