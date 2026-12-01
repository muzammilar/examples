"""Reconcile preserved acknowledgements before stopping or deleting owned state."""

import json
import os
import subprocess
import uuid

from control import (
    ROOT,
    PROJECT,
    SERVICE,
    DOCKER,
    command,
    owned,
    save,
    active_backend,
)
from experiments import fence, readback, running_actors
from lifecycle_evidence import Checker

SERVICES = ["openobserve", "openobserve-sync"]


def cases(service):
    for relative in Checker(ROOT).check("cases", service=service):
        yield ROOT / relative


def witnesses():
    return Checker(ROOT).check("witnesses")


def incarnation_row(row):
    return {
        "Id": row["Id"],
        "RestartCount": row["RestartCount"],
        "State": {
            key: row["State"][key]
            for key in (
                "Running",
                "Restarting",
                "Paused",
                "Dead",
                "Pid",
                "Status",
                "StartedAt",
                "FinishedAt",
            )
        },
        "Mounts": [
            {key: mount[key] for key in ("Type", "Name") if key in mount}
            for mount in row["Mounts"]
        ],
    }


def stop_preserving():
    checker = Checker(ROOT)
    checker.check("pre-stop", actors=running_actors())
    for service in SERVICES:
        if command("ps", "--all", "--quiet", service).stdout.strip():
            owned(service)
    command("stop", *SERVICES)
    states = {}
    for service in SERVICES:
        if command("ps", "--all", "--quiet", service).stdout.strip():
            row = owned(service)
            states[service] = {
                "id": row["Id"],
                "state": row["State"],
                "mounts": row["Mounts"],
            }
    save(
        ROOT / "results/preserved-stops" / (uuid.uuid4().hex + ".json"),
        {
            "verified_for_destruction": False,
            "services": states,
            "witnesses": witnesses(),
            "scope": "Owned services stopped; all failed cases and data retained. Not a passing teardown.",
        },
    )


def remove():
    checker = Checker(ROOT)
    original = active_backend()
    plan = checker.check("down-plan", service=SERVICE, actors=running_actors())
    destination = ROOT / "results/teardown-audits" / uuid.uuid4().hex
    for relative in plan["cases"]:
        case = ROOT / relative
        directory = case / "openobserve"
        fence(directory)
        readback(case / "fixture.json", directory, destination / case.name)
    checker.check("down-stable", service=SERVICE, plan=plan, actors=running_actors())
    current = owned(SERVICE)
    for key in ("Id", "RestartCount"):
        if current[key] != original[key]:
            raise RuntimeError("Backend identity changed during readback")
    if current["State"]["StartedAt"] != original["State"]["StartedAt"]:
        raise RuntimeError("Backend restarted during readback")
    subprocess.run(
        [*DOCKER, "stop", "--time", "10", original["Id"]],
        check=True,
        capture_output=True,
        text=True,
        timeout=60,
    )
    row = owned(SERVICE)
    if (row["Id"], row["RestartCount"], row["State"]["StartedAt"]) != (
        original["Id"],
        original["RestartCount"],
        original["State"]["StartedAt"],
    ):
        raise RuntimeError("Backend replaced or restarted during stop")
    receipt = checker.check(
        "down-receipt",
        service=SERVICE,
        plan=plan,
        actors=running_actors(),
        container=incarnation_row(row),
    )
    save(ROOT / "results/verified-down" / (SERVICE + ".json"), receipt)


def destroy():
    checker = Checker(ROOT)
    roles = [
        "prometheus",
        "loki",
        "tempo",
        "grafana",
        "grafana-collector",
        "signoz-clickhouse",
        "signoz-keeper",
        "signoz-postgres",
        "signoz-app",
        "signoz-collector",
        "clickstack-clickhouse",
        "clickstack-mongo",
        "clickstack-app",
        "clickstack-collector",
    ]
    foreign = [
        role for role in roles if command("ps", "--all", "--quiet", role).stdout.strip()
    ]
    actors = running_actors()
    # Refuse foreign platforms/actors before collecting any cleanup candidate.
    if foreign or actors:
        checker.check("destroy", project=PROJECT, foreign_roles=foreign, actors=actors)
    backends = []
    for service in SERVICES:
        if not command("ps", "--all", "--quiet", service).stdout.strip():
            if list(cases(service)):
                raise RuntimeError(
                    "Preserved cases lack their owned backend container: " + service
                )
            probe = subprocess.run(
                [*DOCKER, "volume", "inspect", PROJECT + "_" + service],
                capture_output=True,
                text=True,
                timeout=60,
            )
            backends.append(
                {
                    "service": service,
                    "container": None,
                    "volume_present": probe.returncode == 0,
                }
            )
            continue
        row = owned(service)
        volumes = []
        for mount in row["Mounts"]:
            if mount["Type"] == "volume":
                (metadata,) = json.loads(
                    subprocess.check_output(
                        [*DOCKER, "volume", "inspect", mount["Name"]],
                        text=True,
                        timeout=60,
                    )
                )
                volumes.append(
                    {
                        "Name": metadata["Name"],
                        "project": (metadata.get("Labels") or {}).get(
                            "com.docker.compose.project"
                        ),
                    }
                )
        backends.append(
            {"service": service, "container": incarnation_row(row), "volumes": volumes}
        )
    # An inspect error is unknown until successful complete listings prove absence.
    names = subprocess.check_output(
        [*DOCKER, "volume", "ls", "--quiet"], text=True, timeout=60
    ).splitlines()
    labelled = subprocess.check_output(
        [
            *DOCKER,
            "volume",
            "ls",
            "--quiet",
            "--filter",
            "label=com.docker.compose.project=" + PROJECT,
        ],
        text=True,
        timeout=60,
    ).splitlines()
    plan = checker.check(
        "destroy",
        project=PROJECT,
        foreign_roles=foreign,
        actors=actors,
        backends=backends,
        volume_names=names,
        project_volume_names=labelled,
    )
    command(
        "--profile",
        "openobserve",
        "--profile",
        "openobserve-buffered",
        "--profile",
        "tools",
        "down",
        "--volumes",
    )
    for kind in ["container", "volume", "network"]:
        remaining = subprocess.check_output(
            [
                *DOCKER,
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
    receipt = ROOT / "results/teardowns" / (uuid.uuid4().hex + ".json")
    save(receipt, {"owned_resources_absent": True, "witnesses": plan["witnesses"]})
    registry = ROOT / "results/retired-cases.json"
    values = json.loads(registry.read_text()) if registry.exists() else {}
    values.update(
        {
            case.name: str(receipt.relative_to(ROOT))
            for case in (ROOT / relative for relative in plan["active_cases"])
        }
    )
    save(registry, values)


def execute(mode):
    if mode == "preserve-stop":
        stop_preserving()
    elif mode == "down":
        remove()
    elif mode == "docker-down":
        destroy()
    else:
        from control import driver_control, verify_control

        controls = [
            case
            for case in cases(SERVICE)
            if json.loads((case / "case.json").read_text())["kind"] == "driver-control"
        ]
        if not controls:
            if mode != "up":
                raise RuntimeError("Run make up first")
            driver_control()
            controls = list(cases(SERVICE))
        os.environ["CASE"] = controls[-1].name
        verify_control()
