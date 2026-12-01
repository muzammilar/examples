"""Native Foundry-derived local SigNoz bootstrap; no workload qualification implied."""

import json
import os
from pathlib import Path
import time
import uuid

from ingress_mode import case_service, matches_case

from control import (
    ROOT,
    assert_exclusive_project,
    ALL_BACKENDS,
    command,
    owned,
    save,
    source_manifest,
    tool,
)

ROLES = {
    "signoz-clickhouse": (4000000000, 7 * 2**30),
    "signoz-keeper": (500000000, 512 * 2**20),
    "signoz-postgres": (500000000, 512 * 2**20),
    "signoz-app": (1500000000, 2 * 2**30),
    "signoz-collector": (1500000000, 2 * 2**30),
}
def bootstrap():
    from platform_bootstrap import run

    return run("bootstrap", platform="signoz")


def active():
    assert_exclusive_project()
    for rival in ALL_BACKENDS:
        if rival not in ROLES and command("ps", "--quiet", rival).stdout.strip():
            raise RuntimeError("A competing native platform is active")
    for role, budget in ROLES.items():
        row = owned(role)
        if (
            not row["State"]["Running"]
            or row["State"]["Paused"]
            or (row["HostConfig"]["NanoCpus"], row["HostConfig"]["Memory"]) != budget
        ):
            raise RuntimeError("Effective native topology/budget differs: " + role)


def driver_control():
    active()
    if command(
        "ps", "--quiet", "incident-workload", "incident-publisher", "incident-reader"
    ).stdout.strip():
        raise RuntimeError("A live actor prevents input")
    if any(
        matches_case(json.loads(p.read_text()), "signoz")
        for p in (ROOT / "results/cases").glob("*/case.json")
    ):
        raise RuntimeError("Prior native input must be reconciled first")
    identifier = uuid.uuid4().hex
    path = ROOT / "results/cases" / identifier
    fixture = {
        "run": identifier,
        "payload_seed": "b4587bd2c2314cc7a7c4062660ad874c",
        "start_ms": int(time.time() - 7200) * 1000,
        "requests": 100,
        "logs_per_request": 100,
        "metric_points": 100,
    }
    save(
        path / "case.json",
        {
            "kind": "driver-control",
            "backend": "signoz",
            "service": case_service("signoz"),
            "qualification": "pending full native-value oracle",
        },
    )
    save(path / "fixture.json", fixture)
    source_manifest(path)
    result = tool(
        "--mode=publish",
        "--backend=signoz",
        "--fixture=/" + str((path / "fixture.json").relative_to(ROOT)),
        "--output=/" + str((path / "signoz").relative_to(ROOT)),
        check=False,
    )
    (path / "publisher.log").write_text(result.stdout + "\n" + result.stderr)
    summaries = [
        json.loads(line) for line in result.stdout.splitlines() if line.strip()
    ]
    if (
        result.returncode
        or len(summaries) != 3
        or any(
            not row["completed"] or row["unacknowledged_requests"] for row in summaries
        )
    ):
        raise RuntimeError("Native admission failed; preserve original input")
    from experiments import fence

    fence(path / "signoz")
    until = time.monotonic() + 30
    attempt = 0
    while time.monotonic() < until:
        attempt += 1
        sample = tool(
            "--mode=sample",
            "--backend=signoz",
            "--fixture=/" + str((path / "fixture.json").relative_to(ROOT)),
            check=False,
        )
        (path / ("sample-" + str(attempt) + ".jsonl")).write_text(sample.stdout)
        (path / ("sample-" + str(attempt) + ".log")).write_text(sample.stderr)
        rows = [json.loads(line) for line in sample.stdout.splitlines() if line.strip()]
        if (
            sample.returncode == 0
            and len(rows) == 4
            and all(row["rows"] for row in rows)
        ):
            save(
                path / "status.json",
                {
                    "source_admission_passed": True,
                    "native_samples_visible": True,
                    "qualified": False,
                    "scope": "Small source admission/samples only; independent full values and recovery unqualified",
                },
            )
            print(path)
            return
        time.sleep(1)
    raise TimeoutError("Native samples did not become visible; preserve original input")


def verify_control():
    from experiments import fence, readback, running_actors

    active()
    if running_actors():
        raise RuntimeError("Live actors prevent frozen native readback")
    identifier = os.environ.get("CASE", "")
    if not identifier:
        controls = [
            p.parent
            for p in (ROOT / "results/cases").glob("*/case.json")
            if matches_case(json.loads(p.read_text()), "signoz")
            and json.loads(p.read_text())["kind"] == "driver-control"
        ]
        if not controls:
            raise RuntimeError("Create the small native control first")
        identifier = max(controls, key=lambda p: p.stat().st_mtime_ns).name
    if len(identifier) != 32 or any(c not in "0123456789abcdef" for c in identifier):
        raise ValueError("Invalid preserved case ID")
    path = ROOT / "results/cases" / identifier
    if not matches_case(json.loads((path / "case.json").read_text()), "signoz"):
        raise RuntimeError("Wrong native backend")
    directory = path / "signoz"
    if not (directory / "fenced.json").exists():
        raise RuntimeError("Unfenced source requires investigation")
    fence(directory)
    destination = path / "readbacks" / uuid.uuid4().hex
    source_manifest(destination)
    passed = False
    try:
        readback(path / "fixture.json", directory, destination, "signoz")
        passed = True
        print(destination)
    finally:
        save(
            destination / "status.json",
            {"common_projection_passed": passed, "lossless_otlp_roundtrip": False},
        )


def preserved_cases():
    return [
        path.parent
        for path in sorted((ROOT / "results/cases").glob("*/case.json"))
        if matches_case(json.loads(path.read_text()), "signoz")
    ]


def preserve_stop():
    from experiments import running_actors
    from lifecycle import witnesses

    if running_actors():
        raise RuntimeError("Live actors prevent stopping native storage")
    for role in ROLES:
        owned(role)
    command("stop", *ROLES)
    save(
        ROOT / "results/preserved-stops" / ("signoz-" + uuid.uuid4().hex + ".json"),
        {
            "verified_for_destruction": False,
            "services": {
                role: {key: row[key] for key in ["Id", "State", "Mounts"]}
                for role in ROLES
                for row in [owned(role)]
            },
            "witnesses": witnesses(),
            "scope": "Services stopped; original volumes and failed evidence retained",
        },
    )


def remove():
    from experiments import fence, readback, running_actors

    active()
    if running_actors():
        raise RuntimeError("Live actors prevent teardown")
    paths = preserved_cases()
    for path in paths:
        status = path / "status.json"
        if (
            status.exists()
            and json.loads(status.read_text()).get("common_projection_passed") is False
        ):
            raise RuntimeError(
                "Known failed SigNoz case must be preserved: " + path.name
            )
    destination = ROOT / "results/teardown-audits" / uuid.uuid4().hex
    for path in paths:
        directory = path / "signoz"
        if not any(directory.glob("*/requests.jsonl")):
            continue
        if not (directory / "fenced.json").exists():
            raise RuntimeError("Unfenced native input must be investigated")
        fence(directory)
        readback(path / "fixture.json", directory, destination / path.name, "signoz")
    preserve_stop()


def execute(mode):
    if mode == "bootstrap":
        bootstrap()
    elif mode == "up":
        if not preserved_cases():
            driver_control()
        verify_control()
    elif mode == "down":
        remove()
    elif mode == "preserve-stop":
        preserve_stop()
    elif mode == "docker-down":
        raise RuntimeError("Destruction is unqualified; preserve native SigNoz data")
    elif mode in ["full", "ingress-crash"]:
        from experiments import run

        run("healthy" if mode == "full" else mode, "signoz")
    elif mode in ["verify-control", "test"]:
        verify_control()
    elif mode == "driver-control":
        driver_control()
    elif mode == "status":
        print(command("ps", "--all", *ROLES).stdout)
    else:
        raise RuntimeError(
            "SigNoz bootstrap in progress; lifecycle case not implemented: " + mode
        )
