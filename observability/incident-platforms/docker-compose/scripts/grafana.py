"""Whole native Grafana/Prometheus/Loki/Tempo profile; no previous lab state."""

import json
import os
import time
import uuid

from control import (
    ROOT,
    assert_exclusive_project,
    command,
    owned,
    save,
    source_manifest,
    tool,
)

ROLES = ("prometheus", "loki", "tempo", "grafana", "grafana-collector")


def active():
    from platform_bootstrap import run

    run("active")


def bootstrap():
    from platform_bootstrap import run

    run("bootstrap")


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
