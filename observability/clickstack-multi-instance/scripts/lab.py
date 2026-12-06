"""Owned Compose lifecycle and cross-replica native API tests."""

import json
import os
from pathlib import Path
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
PROJECT = "obs-clickstack-multi-instance"
ROLES = [
    "clickstack-clickhouse",
    "mongo1",
    "mongo2",
    "mongo3",
    "app1",
    "app2",
    "alert-scheduler",
    "collector1",
    "collector2",
    "gateway",
]
ACTORS = ["incident-workload", "incident-publisher", "incident-reader"]
ENDPOINT = os.environ.get("DOCKER_HOST")
if ENDPOINT is None:
    ENDPOINT = subprocess.check_output(
        ["docker", "context", "inspect", "--format", '{{(index .Endpoints "docker").Host}}'],
        text=True,
        timeout=15,
    )
ENDPOINT = ENDPOINT.strip()
if not ENDPOINT.startswith("unix:///") or any(c in ENDPOINT for c in "\n\r\0"):
    raise RuntimeError("Local absolute Unix Docker endpoint required")
os.environ["DOCKER_HOST"] = ENDPOINT
os.environ.pop("DOCKER_CONTEXT", None)
os.environ.setdefault("LAB_UID", str(os.getuid()))
DOCKER = ["docker", "--host", ENDPOINT]


def command(*args, check=True):
    result = subprocess.run(
        [*DOCKER, "compose", "--project-name", PROJECT, *args],
        cwd=ROOT,
        text=True,
        capture_output=True,
        timeout=660,
    )
    if check and result.returncode:
        raise RuntimeError(result.stdout + result.stderr)
    return result


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2) + "\n")


def owned(role):
    identifier = command("ps", "--all", "--quiet", role).stdout.strip()
    if not identifier or "\n" in identifier:
        raise RuntimeError("Expected one owned container: " + role)
    row = json.loads(
        subprocess.check_output([*DOCKER, "inspect", identifier], text=True)
    )[0]
    labels = row["Config"]["Labels"]
    if (
        labels.get("com.docker.compose.project") != PROJECT
        or labels.get("com.docker.compose.project.working_dir") != str(ROOT)
        or labels.get("com.docker.compose.service") != role
    ):
        raise RuntimeError("Foreign container")
    return row


def bootstrap():
    from application import wait_ready, login

    if command("ps", "--quiet", *ACTORS).stdout.strip():
        raise RuntimeError("Live actors prevent setup")
    command(
        "up",
        "-d",
        "--pull",
        "never",
        "clickstack-clickhouse",
        "mongo1",
        "mongo2",
        "mongo3",
    )
    deadline = time.monotonic() + 90
    while True:
        result = command(
            "exec",
            "-T",
            "mongo1",
            "mongosh",
            "--quiet",
            "--eval",
            "try {rs.status()} catch(e) {rs.initiate({_id:'lab',members:[{_id:0,host:'mongo1:27017'},{_id:1,host:'mongo2:27017'},{_id:2,host:'mongo3:27017'}]})}",
            check=False,
        )
        if result.returncode == 0:
            break
        if time.monotonic() > deadline:
            raise TimeoutError("MongoDB startup")
        time.sleep(1)
    command(
        "up",
        "-d",
        "--pull",
        "never",
        "app1",
        "app2",
        "alert-scheduler",
        "gateway",
        "collector1",
        "collector2",
    )
    for host in ["app1:8000", "app2:8000", "gateway:8000"]:
        wait_ready(host)
    login()  # OpAMP needs an organization before configuring collectors.
    for host in ["collector1:13133", "collector2:13133"]:
        wait_ready(host, "/")
    rows = {role: owned(role) for role in ROLES}
    if any(
        not row["State"]["Running"] or row["State"]["OOMKilled"]
        for row in rows.values()
    ):
        raise RuntimeError("Native role is not healthy/running")
    if (
        sum(row["HostConfig"]["NanoCpus"] for row in rows.values()) > 8_000_000_000
        or sum(row["HostConfig"]["Memory"] for row in rows.values()) > 12 * 2**30
    ):
        raise RuntimeError("Effective whole-platform resource budget exceeded")
    save(
        ROOT / "results/bootstrap.json",
        {
            role: {
                key: row[key]
                for key in ["Id", "Image", "State", "HostConfig", "Mounts"]
            }
            for role, row in rows.items()
        },
    )


def main():
    mode = sys.argv[1]
    if mode == "check":
        command("config", "--quiet")
        command("build", "incident-workload")
    elif mode == "docker-up":
        configuration = json.loads(command("config", "--format", "json").stdout)
        anonymous = ROOT / ".build/anonymous-docker"
        anonymous.mkdir(parents=True, exist_ok=True)
        (anonymous / "config.json").write_text("{}\n")
        for image in sorted(
            {configuration["services"][role]["image"] for role in ROLES}
        ):
            if subprocess.run(
                [*DOCKER, "image", "inspect", image], capture_output=True
            ).returncode:
                subprocess.run(
                    ["docker", "--config", str(anonymous), *DOCKER[1:], "pull", image],
                    check=True,
                    timeout=660,
                )
        bootstrap()
    elif mode in ["up", "test"]:
        from application import api_test

        api_test()
        from telemetry import case_paths, run, verify

        if mode == "up" and not case_paths():
            run("control", requests=100)
        elif not case_paths():
            raise RuntimeError("Run make up to create the small telemetry control")
        else:
            for fixture in case_paths():
                if json.loads(fixture.read_text())["requests"] == 100:
                    verify(fixture)
    elif mode == "query-failover":
        from application import query_failover

        query_failover()
    elif mode in ["full", "failover-app", "failover-collector", "failover-metadata"]:
        from telemetry import run

        run(mode)
    elif mode in ["preserve-stop", "down"]:
        from lifecycle import stop

        stop(preserve=mode == "preserve-stop")
    elif mode == "docker-down":
        from lifecycle import destroy

        destroy()
    elif mode == "status":
        print(command("ps", "--all").stdout)
    else:
        raise ValueError("Operational case not implemented yet: " + mode)


if __name__ == "__main__":
    main()
