"""Native ClickStack bootstrap; preserve native services, schema and OpAMP."""

import json
import os
from pathlib import Path
import subprocess
import time
import uuid

from ingress_mode import case_service, matches_case

from control import (
    ROOT,
    assert_exclusive_project,
    DOCKER,
    ALL_BACKENDS,
    command,
    owned,
    save,
    tool,
    source_manifest,
)

ROLES = {
    "clickstack-clickhouse": (4000000000, 7 * 2**30),
    "clickstack-mongo": (1000000000, 2**30),
    "clickstack-app": (1500000000, 2 * 2**30),
    "clickstack-collector": (1500000000, 2 * 2**30),
}


def bootstrap():
    from platform_bootstrap import run

    return run("bootstrap", platform="clickstack")


def active():
    assert_exclusive_project()
    if command("ps", "--quiet", "openobserve", "openobserve-sync").stdout.strip():
        raise RuntimeError("Competing platform is active")
    configuration = json.loads(
        command("--profile", "clickstack", "config", "--format", "json").stdout
    )
    for role, budget in ROLES.items():
        row = owned(role)
        if (
            not row["State"]["Running"]
            or row["State"]["Paused"]
            or (row["HostConfig"]["NanoCpus"], row["HostConfig"]["Memory"]) != budget
            or row["Config"]["Image"] != configuration["services"][role]["image"]
        ):
            raise RuntimeError(
                "Effective native topology/image/budget differs: " + role
            )


def driver_control():
    if command(
        "ps",
        "--quiet",
        "openobserve",
        "openobserve-sync",
        "incident-publisher",
        "incident-reader",
        "incident-workload",
    ).stdout.strip():
        raise RuntimeError("Another platform or workload is active")
    for role, budget in ROLES.items():
        row = owned(role)
        if (
            not row["State"]["Running"]
            or (row["HostConfig"]["NanoCpus"], row["HostConfig"]["Memory"]) != budget
        ):
            raise RuntimeError("Native ClickStack budget or running topology differs")
    for metadata in (ROOT / "results/cases").glob("*/case.json"):
        if matches_case(json.loads(metadata.read_text()), "clickstack"):
            raise RuntimeError(
                "Existing ClickStack input must be reconciled before a new driver control"
            )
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
            "backend": "clickstack",
            "service": case_service("clickstack"),
            "qualification": "pending native full-value oracle",
        },
    )
    save(path / "fixture.json", fixture)
    source_manifest(path)
    schema = tool("--mode=schema", "--backend=clickstack")
    (path / "native-schema.json").write_text(schema.stdout)
    response = tool(
        "--mode=publish",
        "--backend=clickstack",
        "--fixture=/" + str((path / "fixture.json").relative_to(ROOT)),
        "--output=/" + str((path / "clickstack").relative_to(ROOT)),
        check=False,
    )
    (path / "publisher.log").write_text(response.stdout + "\n" + response.stderr)
    summaries = [
        json.loads(line) for line in response.stdout.splitlines() if line.strip()
    ]
    if (
        response.returncode
        or len(summaries) != 3
        or any(
            not row["completed"] or row["unacknowledged_requests"] for row in summaries
        )
    ):
        raise RuntimeError("Small native admission failed; preserve original histories")
    from experiments import fence

    fence(path / "clickstack")
    deadline = time.monotonic() + 30
    attempt = 0
    while time.monotonic() < deadline:
        attempt += 1
        response = tool(
            "--mode=sample",
            "--backend=clickstack",
            "--fixture=/" + str((path / "fixture.json").relative_to(ROOT)),
            check=False,
        )
        (path / ("sample-" + str(attempt) + ".jsonl")).write_text(response.stdout)
        (path / ("sample-" + str(attempt) + ".log")).write_text(response.stderr)
        rows = [
            json.loads(line) for line in response.stdout.splitlines() if line.strip()
        ]
        if (
            not response.returncode
            and len(rows) == 3
            and all(row["rows"] for row in rows)
        ):
            save(
                path / "status.json",
                {
                    "source_admission_passed": True,
                    "all_signal_samples_visible": True,
                    "qualified": False,
                    "scope": "Small native samples only; full values and crash survival not qualified",
                },
            )
            print(path)
            return
        time.sleep(1)
    raise TimeoutError("Small native samples did not become visible; preserve input")


def verify_control():
    if command(
        "ps",
        "--quiet",
        "openobserve",
        "openobserve-sync",
        "incident-publisher",
        "incident-reader",
        "incident-workload",
    ).stdout.strip():
        raise RuntimeError(
            "A competing platform or live actor prevents frozen native readback"
        )
    for role, budget in ROLES.items():
        row = owned(role)
        if (
            not row["State"]["Running"]
            or (row["HostConfig"]["NanoCpus"], row["HostConfig"]["Memory"]) != budget
        ):
            raise RuntimeError("Effective native topology/budget differs: " + role)
    identifier = os.environ.get("CASE", "")
    if not identifier:
        controls = [
            p.parent
            for p in (ROOT / "results/cases").glob("*/case.json")
            if matches_case(json.loads(p.read_text()), "clickstack")
            and json.loads(p.read_text())["kind"] == "driver-control"
        ]
        if not controls:
            raise RuntimeError("Create the small driver control first")
        identifier = max(controls, key=lambda p: p.stat().st_mtime_ns).name
    if len(identifier) != 32 or any(c not in "0123456789abcdef" for c in identifier):
        raise ValueError("Invalid preserved case ID")
    path = ROOT / "results/cases" / identifier
    if not matches_case(json.loads((path / "case.json").read_text()), "clickstack"):
        raise RuntimeError("Wrong native backend for case")
    if not (path / "clickstack/fenced.json").exists():
        raise RuntimeError("Investigate an unfenced publication before readback")
    from experiments import fence

    fence(path / "clickstack")
    destination = path / "readbacks" / uuid.uuid4().hex
    source_manifest(destination)
    report = destination / "readback.json"
    result = tool(
        "--mode=verify",
        "--backend=clickstack",
        "--fixture=/" + str((path / "fixture.json").relative_to(ROOT)),
        "--output=/" + str((path / "clickstack").relative_to(ROOT)),
        "--report=/" + str(report.relative_to(ROOT)),
        check=False,
    )
    (destination / "readback.log").write_text(result.stdout + "\n" + result.stderr)
    save(
        destination / "status.json",
        {
            "common_projection_passed": result.returncode == 0,
            "lossless_otlp_roundtrip": False,
        },
    )
    if result.returncode:
        raise RuntimeError(
            "Native full-value oracle failed; preserve original data/report"
        )
    print(destination)


def remove():
    from experiments import running_actors, readback, fence
    from lifecycle import witnesses

    active()
    if running_actors():
        raise RuntimeError("Live actors prevent teardown")
    paths = [
        p.parent
        for p in (ROOT / "results/cases").glob("*/case.json")
        if matches_case(json.loads(p.read_text()), "clickstack")
    ]
    for path in paths:
        if not any((path / "clickstack").glob("*/requests.jsonl")):
            continue
        status = path / "status.json"
        if (
            status.exists()
            and json.loads(status.read_text()).get("common_projection_passed") is False
        ):
            raise RuntimeError(
                "Known failed ClickStack case blocks destruction; preserve/recover "
                + path.name
            )
    destination = ROOT / "results/teardown-audits" / uuid.uuid4().hex
    for path in paths:
        directory = path / "clickstack"
        if not any(directory.glob("*/requests.jsonl")):
            continue
        if not (directory / "fenced.json").exists():
            raise RuntimeError("Unfenced native input must be investigated")
        fence(directory)
        readback(
            path / "fixture.json", directory, destination / path.name, "clickstack"
        )
    command("stop", *ROLES)
    rows = {role: owned(role) for role in ROLES}
    save(
        ROOT / "results/verified-down/clickstack.json",
        {
            "verified": True,
            "containers": {role: row["Id"] for role, row in rows.items()},
            "witnesses": witnesses(),
            "scope": "All native acknowledged values reconciled before stopping; data retained until project-wide verified destruction",
        },
    )


def preserve_stop():
    from experiments import running_actors
    from lifecycle import witnesses

    if running_actors():
        raise RuntimeError("Live actors must stop before preserving native services")
    for role in ROLES:
        owned(role)
    command("stop", *ROLES)
    rows = {role: owned(role) for role in ROLES}
    save(
        ROOT / "results/preserved-stops" / ("clickstack-" + uuid.uuid4().hex + ".json"),
        {
            "verified_for_destruction": False,
            "services": {
                role: {"id": row["Id"], "state": row["State"], "mounts": row["Mounts"]}
                for role, row in rows.items()
            },
            "witnesses": witnesses(),
            "scope": "Native failed data and all volumes retained; not a deletion receipt",
        },
    )


def execute(mode):
    if mode == "bootstrap":
        bootstrap()
    elif mode == "up":
        if not any(
            matches_case(json.loads(p.read_text()), "clickstack")
            for p in (ROOT / "results/cases").glob("*/case.json")
        ):
            driver_control()
        verify_control()
    elif mode == "down":
        remove()
    elif mode == "preserve-stop":
        preserve_stop()
    elif mode == "docker-down":
        from lifecycle import destroy

        destroy()
    elif mode in ["full", "ingress-crash"]:
        from experiments import run

        run("healthy" if mode == "full" else mode, "clickstack")
    elif mode == "driver-control":
        driver_control()
    elif mode in ["verify-control", "test"]:
        verify_control()
    elif mode == "status":
        print(command("ps", "--all", *ROLES).stdout)
    else:
        raise RuntimeError(
            "ClickStack native bootstrap is in progress; this lifecycle case is not implemented: "
            + mode
        )
