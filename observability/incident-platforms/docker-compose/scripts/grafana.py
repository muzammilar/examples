"""Whole native Grafana/Prometheus/Loki/Tempo profile; no previous lab state."""

import json
import os
import subprocess
import time
import uuid

from control import (
    ROOT,
    assert_exclusive_project,
    ALL_BACKENDS,
    DOCKER,
    command,
    owned,
    save,
    source_manifest,
    tool,
)

ROLES = {
    "prometheus": (2_000_000_000, 3 * 2**30),
    "loki": (2_000_000_000, 4 * 2**30),
    "tempo": (2_000_000_000, 3 * 2**30),
    "grafana": (1_500_000_000, 1536 * 2**20),
    "grafana-collector": (500_000_000, 512 * 2**20),
}


def active():
    assert_exclusive_project()
    config = json.loads(
        command("--profile", "grafana", "config", "--format", "json").stdout
    )
    for role in ALL_BACKENDS:
        if role not in ROLES and command("ps", "--quiet", role).stdout.strip():
            raise RuntimeError("A competing platform is active: " + role)
    for role, budget in ROLES.items():
        row = owned(role)
        if (
            row["Config"]["Image"] != config["services"][role]["image"]
            or not row["State"]["Running"]
            or row["State"]["Paused"]
            or (row["HostConfig"]["NanoCpus"], row["HostConfig"]["Memory"]) != budget
        ):
            raise RuntimeError("Effective native role/budget differs: " + role)


def bootstrap():
    assert_exclusive_project()
    from experiments import running_actors

    if running_actors():
        raise RuntimeError("Live actors prevent setup")
    for role in ALL_BACKENDS:
        if role not in ROLES and command("ps", "--quiet", role).stdout.strip():
            raise RuntimeError("Stop/preserve previous platform first: " + role)
    path = ROOT / "results/platforms/grafana/bootstrap" / uuid.uuid4().hex
    path.mkdir(parents=True)
    source_manifest(path)
    config = json.loads(
        command("--profile", "grafana", "config", "--format", "json").stdout
    )
    save(path / "configuration.json", config)
    anonymous = ROOT / ".build/anonymous-docker"
    anonymous.mkdir(parents=True, exist_ok=True)
    (anonymous / "config.json").write_text("{}\n")
    for role in ROLES:
        image = config["services"][role]["image"]
        if subprocess.run(
            [*DOCKER, "image", "inspect", image], capture_output=True
        ).returncode:
            with (path / (role + "-pull.log")).open("w") as log:
                subprocess.run(
                    ["docker", "--config", str(anonymous), *DOCKER[1:], "pull", image],
                    stdout=log,
                    stderr=subprocess.STDOUT,
                    check=True,
                    timeout=660,
                )
    capacity = json.loads(tool("--mode=filesystem").stdout)
    save(path / "filesystem.json", capacity)
    if capacity["filesystem_available_bytes"] < 8 * 2**30:
        raise RuntimeError("Fewer than 8 GiB free after artifact download; no input")
    for role in [
        "grafana-prometheus-init",
        "grafana-loki-init",
        "grafana-tempo-init",
        "grafana-app-init",
    ]:
        response = command("run", "--rm", "--no-deps", role)
        (path / (role + ".log")).write_text(response.stdout + response.stderr)
    command("up", "--detach", "--no-recreate", "--pull", "never", *ROLES)
    active()
    save(
        path / "effective-roles.json",
        {
            role: {k: row[k] for k in ["Id", "Image", "Mounts", "HostConfig"]}
            for role in ROLES
            for row in [owned(role)]
        },
    )
    until = time.monotonic() + 180
    while time.monotonic() < until:
        result = tool("--mode=health", "--backend=grafana", check=False)
        (path / "health.log").write_text(result.stdout + result.stderr)
        if result.returncode == 0:
            save(
                path / "status.json",
                {"native_roles_ready": True, "source_qualified": False},
            )
            print(path)
            return
        time.sleep(1)
    raise TimeoutError("Whole native Grafana profile not ready; preserve setup logs")


def cases():
    return [
        p.parent
        for p in sorted((ROOT / "results/cases").glob("*/case.json"))
        if json.loads(p.read_text())["backend"] == "grafana"
    ]


def verify_control():
    from experiments import running_actors, fence, readback

    active()
    if running_actors():
        raise RuntimeError("Live actors prevent frozen readback")
    identifier = os.environ.get("CASE", "")
    if not identifier:
        controls = [
            p
            for p in cases()
            if json.loads((p / "case.json").read_text())["kind"] == "driver-control"
        ]
        if not controls:
            raise RuntimeError("Run the small source control first")
        identifier = controls[-1].name
    if len(identifier) != 32 or any(c not in "0123456789abcdef" for c in identifier):
        raise ValueError("Invalid owned case ID")
    path = ROOT / "results/cases" / identifier
    if json.loads((path / "case.json").read_text())["backend"] != "grafana":
        raise RuntimeError("Wrong backend")
    if not (path / "grafana/fenced.json").exists():
        raise RuntimeError("Unfenced input requires investigation")
    fence(path / "grafana")
    destination = path / "readbacks" / uuid.uuid4().hex
    source_manifest(destination)
    passed = False
    try:
        readback(path / "fixture.json", path / "grafana", destination, "grafana")
        passed = True
    finally:
        save(
            destination / "status.json",
            {"common_projection_passed": passed, "lossless_otlp_roundtrip": False},
        )
    print(destination)


def driver_control():
    from corpus_plan import healthy_fixture
    from experiments import fence, running_actors

    active()
    if running_actors() or cases():
        raise RuntimeError("Prior or live input must be reconciled; no reseeding")
    path = ROOT / "results/cases" / uuid.uuid4().hex
    fixture = healthy_fixture()
    fixture.update(run=path.name, requests=100)
    save(path / "fixture.json", fixture)
    save(
        path / "case.json",
        {
            "kind": "driver-control",
            "backend": "grafana",
            "service": "grafana",
            "scope": "Same canonical event-time window; old means previously published, not an earlier event timestamp",
        },
    )
    source_manifest(path)
    result = tool(
        "--mode=publish",
        "--backend=grafana",
        "--fixture=/" + str((path / "fixture.json").relative_to(ROOT)),
        "--output=/" + str((path / "grafana").relative_to(ROOT)),
        check=False,
    )
    (path / "publisher.log").write_text(result.stdout + result.stderr)
    if result.returncode:
        raise RuntimeError("Native small publisher failed; preserve original input")
    fence(path / "grafana")
    time.sleep(6)
    os.environ["CASE"] = path.name
    verify_control()


def stop(preserve=False):
    from experiments import running_actors, readback
    from lifecycle import witnesses

    if running_actors():
        raise RuntimeError("Live actors prevent stopping storage")
    if not preserve:
        for path in cases():
            if (path / "status.json").exists() and json.loads(
                (path / "status.json").read_text()
            ).get("common_projection_passed") is False:
                raise RuntimeError("Failed case must be preserved")
            if any((path / "grafana").glob("*/requests.jsonl")):
                if not (path / "grafana/fenced.json").exists():
                    raise RuntimeError("Unfenced input requires investigation")
                readback(
                    path / "fixture.json",
                    path / "grafana",
                    ROOT / "results/teardown-audits" / uuid.uuid4().hex,
                    "grafana",
                )
    for role in ROLES:
        owned(role)
    command("stop", *ROLES)
    save(
        ROOT / "results/preserved-stops" / ("grafana-" + uuid.uuid4().hex + ".json"),
        {
            "verified_for_destruction": False,
            "services": {role: owned(role)["State"] for role in ROLES},
            "witnesses": witnesses(),
            "scope": "State retained; destructive lifecycle unqualified, including known older Loki restart failure",
        },
    )


def execute(mode):
    if mode == "bootstrap":
        bootstrap()
    elif mode in ["up", "driver-control"]:
        if not cases():
            driver_control()
        else:
            verify_control()
    elif mode in ["test", "verify-control"]:
        verify_control()
    elif mode in ["full", "ingress-crash"]:
        from experiments import run

        run("healthy" if mode == "full" else mode, "grafana")
    elif mode in ["down", "preserve-stop"]:
        stop(preserve=mode == "preserve-stop")
    elif mode == "docker-down":
        raise RuntimeError("Destruction unqualified; preserve all Grafana state")
    elif mode == "status":
        print(command("ps", "--all", *ROLES).stdout)
    else:
        raise ValueError("Unimplemented native Grafana case: " + mode)
