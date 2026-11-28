"""Bounded OTLP publication, live readback, role faults and frozen reconciliation."""

import hashlib
import json
import subprocess
import time
import uuid

from lab import (
    ROOT,
    PROJECT,
    ROLES,
    ACTORS,
    DOCKER,
    command,
    owned,
    save,
)

from application import request, login, wait_ready


def case_paths():
    return sorted((ROOT / "results/cases").glob("*/fixture.json"))


def phase(value):
    (ROOT / "results/phase").write_text(value)


def read_events(path):
    if not path.exists():
        return []
    raw = path.read_bytes()
    return [json.loads(line) for line in raw.splitlines() if line.endswith(b"}")]


def fence(path):
    hashes = {
        s: hashlib.sha256((path / s / "requests.jsonl").read_bytes()).hexdigest()
        for s in ["metrics", "logs", "traces"]
    }
    proof = path / "fenced.json"
    if proof.exists() and json.loads(proof.read_text())["histories"] != hashes:
        raise RuntimeError("Frozen histories changed")
    save(proof, {"actors_stopped": True, "histories": hashes})


def verify(fixture):
    case = fixture.parent
    path = case / "telemetry"
    if not (path / "fenced.json").exists():
        raise RuntimeError("Unfenced source must be investigated")
    fence(path)
    destination = case / "readbacks" / uuid.uuid4().hex
    destination.mkdir(parents=True)
    response = command(
        "run",
        "--rm",
        "--no-deps",
        "incident-workload",
        "--mode=verify",
        "--backend=clickstack",
        "--fixture=/" + str(fixture.relative_to(ROOT)),
        "--output=/" + str(path.relative_to(ROOT)),
        "--report=/" + str((destination / "readback.json").relative_to(ROOT)),
        check=False,
    )
    (destination / "oracle.log").write_text(response.stdout + response.stderr)
    if response.returncode:
        raise RuntimeError("Independent telemetry oracle failed: " + str(destination))


def storage(path):
    parts = command(
        "exec",
        "-T",
        "clickstack-clickhouse",
        "clickhouse-client",
        "--user",
        "lab",
        "--password",
        "Local-clickstack-only",
        "--query",
        "SELECT table,sum(rows) AS rows,sum(data_compressed_bytes) AS compressed_bytes,sum(data_uncompressed_bytes) AS uncompressed_bytes,sum(bytes_on_disk) AS bytes_on_disk FROM system.parts WHERE active AND database='default' GROUP BY table FORMAT JSONEachRow",
    )
    save(
        path / "native-parts.json",
        {
            "scope": "Native ClickHouse parts; includes retained fixtures and self-telemetry, excludes metadata/collector volumes",
            "tables": [json.loads(line) for line in parts.stdout.splitlines()],
        },
    )
    volumes = {}
    for role in ROLES:
        row = owned(role)
        for mount in row["Mounts"]:
            if mount["Type"] != "volume" or mount["Name"] in volumes:
                continue
            volume = json.loads(
                subprocess.check_output(
                    [*DOCKER, "volume", "inspect", mount["Name"]], text=True
                )
            )[0]
            if (
                volume.get("Labels", {}).get("com.docker.compose.project")
                != "obs-clickstack-multi-instance"
            ):
                raise RuntimeError("Foreign volume")
            result = subprocess.run(
                [
                    *DOCKER,
                    "run",
                    "--rm",
                    "--network",
                    "none",
                    "--read-only",
                    "--cap-drop",
                    "ALL",
                    "--cap-add",
                    "DAC_READ_SEARCH",
                    "--label",
                    "com.docker.compose.project=obs-clickstack-multi-instance",
                    "--label",
                    "com.docker.compose.service=disk-observer",
                    "--cpus",
                    "0.1",
                    "--memory",
                    "64m",
                    "--user",
                    "0:0",
                    "--mount",
                    "type=volume,source=" + mount["Name"] + ",target=/data,readonly",
                    "obs-clickstack-multi-workload:local",
                    "--mode=disk",
                ],
                text=True,
                capture_output=True,
                timeout=120,
            )
            if result.returncode:
                raise RuntimeError(
                    "Read-only storage observation failed: " + result.stderr[-500:]
                )
            volumes[mount["Name"]] = json.loads(result.stdout)
    save(
        path / "disk.json",
        {
            "volumes": volumes,
            "allocated_bytes": sum(v["allocated_bytes"] for v in volumes.values()),
            "scope": "Non-atomic read-only owned-volume scan; not codec ratio or transient peak",
        },
    )


def publication_complete(case):
    fixture = json.loads((case / "fixture.json").read_text())
    expected = {
        "metrics": fixture["requests"] * fixture["metric_points"],
        "logs": fixture["requests"] * fixture["logs_per_request"],
        "traces": fixture["requests"],
    }
    rows = [
        r
        for r in read_events(case / "incident-publisher.log")
        if r.get("signal") in expected
    ]
    if (
        len(rows) != 3
        or {r["signal"] for r in rows} != set(expected)
        or any(
            not r["completed"]
            or r["emitted_items"] != expected[r["signal"]]
            or r["planned_items"] != expected[r["signal"]]
            for r in rows
        )
    ):
        raise RuntimeError(
            "Incomplete publication must not qualify as the full workload"
        )
    return rows


def require_live_actors(actors):
    for identifier, role in actors:
        row = json.loads(
            subprocess.check_output([*DOCKER, "inspect", identifier], text=True)
        )[0]
        labels = row["Config"]["Labels"]
        if (
            not row["State"]["Running"]
            or row["State"]["Paused"]
            or labels.get("com.docker.compose.project") != PROJECT
            or labels.get("com.docker.compose.service") != role
        ):
            raise RuntimeError("Expected owned live workload during metadata election")


def run(kind, requests=10000):
    if command("ps", "--quiet", *ACTORS).stdout.strip():
        raise RuntimeError("A live actor prevents overlapping cases")
    prior = next(
        (
            p
            for p in case_paths()
            if (p.parent / "status.json").exists()
            and json.loads((p.parent / "status.json").read_text()).get("passed")
            and json.loads(p.read_text())["requests"] == 100
        ),
        None,
    )
    if requests > 100 and prior is None:
        raise RuntimeError("Run the verified small control first")
    if kind.startswith("failover-") and not any(
        (p.parent / "status.json").exists()
        and json.loads((p.parent / "status.json").read_text()).get("passed")
        and json.loads((p.parent / "case.json").read_text())["kind"] == "full"
        for p in case_paths()
    ):
        raise RuntimeError("A passing million-record healthy baseline is required")
    identifier = uuid.uuid4().hex
    case = ROOT / "results/cases" / identifier
    path = case / "telemetry"
    path.mkdir(parents=True)
    fixture = case / "fixture.json"
    save(
        fixture,
        {
            "run": identifier,
            "payload_seed": "b4587bd2c2314cc7a7c4062660ad874c",
            "start_ms": int(time.time() - 7200) * 1000,
            "requests": requests,
            "logs_per_request": 100,
            "metric_points": 100,
        },
    )
    save(
        case / "case.json",
        {
            "kind": kind,
            "single_clickhouse_copy": True,
            "whole_platform_cpu": 8,
            "whole_platform_memory_budget_gib": 12,
            "performance_level": 3,
        },
    )
    states = {role: owned(role) for role in ROLES}
    if any(not row["State"]["Running"] for row in states.values()):
        raise RuntimeError("Declared topology is not running")
    save(
        case / "roles.json",
        {
            role: {k: row[k] for k in ["Id", "Image", "State", "HostConfig"]}
            for role, row in states.items()
        },
    )
    manifest = command(
        "run", "--rm", "--no-deps", "incident-workload", "--mode=manifest"
    ).stdout
    actual = dict(line.split(maxsplit=1)[::-1] for line in manifest.splitlines())
    source = ROOT / "incident-workload"
    expected = {
        p.name: hashlib.sha256(p.read_bytes()).hexdigest()
        for p in [*source.glob("*.go"), source / "go.mod", source / "go.sum"]
    }
    if actual != expected:
        raise RuntimeError(
            "Workload image differs from repository source; rebuild first"
        )
    save(case / "source.json", expected)
    capacity = json.loads(
        command(
            "run", "--rm", "--no-deps", "incident-workload", "--mode=filesystem"
        ).stdout
    )
    save(case / "filesystem.json", capacity)
    if capacity["filesystem_available_bytes"] < 8 * 2**30:
        raise RuntimeError("Fewer than 8 GiB free; do not start new input")
    storage(case / "before")
    actors = []
    passed = False
    victim = None
    try:
        phase(kind + ":publish")
        publisher = command(
            "run",
            "-d",
            "--no-deps",
            "incident-publisher",
            "--mode=publish",
            "--backend=clickstack",
            "--fixture=/" + str(fixture.relative_to(ROOT)),
            "--output=/" + str(path.relative_to(ROOT)),
        ).stdout.strip()
        actors.append((publisher, "incident-publisher"))
        if prior:
            reader = command(
                "run",
                "-d",
                "--no-deps",
                "incident-reader",
                "--mode=watch",
                "--backend=clickstack",
                "--fixture=/" + str(fixture.relative_to(ROOT)),
                "--prior-fixture=/" + str(prior.relative_to(ROOT)),
                "--output=/" + str(path.relative_to(ROOT)),
            ).stdout.strip()
            actors.append((reader, "incident-reader"))
        if kind in ["failover-app", "failover-collector", "failover-metadata"]:
            deadline = time.monotonic() + 60
            while True:
                reads = read_events(path / "reader/reads.jsonl")
                if all(
                    any(
                        r["signal"] == s
                        and r["kind"] == "recent"
                        and r["result"] == "visible"
                        for r in reads
                    )
                    for s in ["metrics", "logs", "traces"]
                ):
                    break
                if time.monotonic() > deadline:
                    raise TimeoutError(
                        "No baseline recent visibility; fault not injected"
                    )
                time.sleep(1)
            if kind == "failover-metadata":
                from metadata import primary, replica_status

                before_metadata = replica_status()
                save(case / "metadata-before.json", before_metadata)
                victim = primary(before_metadata)
                if victim is None:
                    raise RuntimeError("No native metadata primary; fault not injected")
            else:
                victim = "app1" if kind == "failover-app" else "collector1"
            cookie = login()
            phase(kind + ":kill")
            start = time.monotonic()
            command("kill", "--signal", "SIGKILL", victim)
            killed = owned(victim)
            if (
                killed["State"]["Running"]
                or killed["State"]["ExitCode"] != 137
                or killed["State"]["OOMKilled"]
            ):
                raise RuntimeError("Fault proof failed")
            save(
                case / "fault-other-roles.json",
                {role: owned(role)["State"] for role in ROLES if role != victim},
            )
            if any(
                not owned(role)["State"]["Running"] for role in ROLES if role != victim
            ):
                raise RuntimeError("An unrelated native role failed during injection")
            if kind == "failover-metadata":
                save(
                    case / "metadata-primary-killed.json",
                    {
                        "victim": victim,
                        "container_id": killed["Id"],
                        "state": killed["State"],
                    },
                )
            probes = []
            while time.monotonic() - start < 10:
                require_live_actors(actors)
                try:
                    probes.append(request("gateway:8000", "/team", cookie=cookie))
                except RuntimeError as error:
                    probes.append({"error": str(error)[-500:]})
                time.sleep(1)
            if kind == "failover-metadata":
                deadline = time.monotonic() + 60
                while time.monotonic() < deadline:
                    require_live_actors(actors)
                    elected = replica_status(exclude=victim)
                    successor = primary(elected)
                    if successor is not None and successor != victim:
                        save(case / "metadata-elected-while-primary-down.json", elected)
                        break
                    time.sleep(1)
                else:
                    raise TimeoutError(
                        "No new metadata primary before old member restart"
                    )
            save(
                case / "fault.json",
                {
                    "victim": victim,
                    "state": killed["State"],
                    "hold_s": time.monotonic() - start,
                    "api_probes": probes,
                },
            )
            command("start", victim)
            if kind == "failover-metadata":
                deadline = time.monotonic() + 90
                while time.monotonic() < deadline:
                    require_live_actors(actors)
                    recovered = replica_status(exclude=victim)
                    healthy = [m for m in recovered["members"] if m.get("health") == 1]
                    if len(healthy) == 3 and sorted(
                        m.get("stateStr") for m in healthy
                    ) == ["PRIMARY", "SECONDARY", "SECONDARY"]:
                        save(case / "metadata-restored.json", recovered)
                        break
                    time.sleep(1)
                else:
                    raise TimeoutError("Metadata redundancy did not recover")
                session_probes = [
                    request(host, "/team", cookie=cookie)
                    for host in ["app1:8000", "app2:8000"]
                ]
                save(
                    case / "metadata-session-probes.json",
                    [
                        {k: v for k, v in probe.items() if k in ["status", "replica"]}
                        for probe in session_probes
                    ],
                )
                if any(probe["status"] != 200 for probe in session_probes):
                    raise RuntimeError(
                        "Existing native session did not survive metadata handoff"
                    )
            elif victim == "app1":
                wait_ready("app1:8000")
            else:
                wait_ready("collector1:13133", "/")
            phase(kind + ":recovery")
        subprocess.run(
            [*DOCKER, "wait", publisher], capture_output=True, check=True, timeout=420
        )
    finally:
        if victim is not None and not owned(victim)["State"]["Running"]:
            command("start", victim)
        # Ask the same workload to stop cleanly before hashing any journals.
        (path / "stop").touch()
        actor_errors = []
        for identifier, role in actors:
            subprocess.run(
                [*DOCKER, "wait", identifier],
                capture_output=True,
                timeout=65,
                check=True,
            )
            row = json.loads(
                subprocess.check_output([*DOCKER, "inspect", identifier], text=True)
            )[0]
            (case / (role + ".log")).write_text(
                subprocess.check_output(
                    [*DOCKER, "logs", identifier], stderr=subprocess.STDOUT, text=True
                )
            )
            save(case / (role + "-exit.json"), row["State"])
            if row["State"]["ExitCode"] or row["State"]["OOMKilled"]:
                actor_errors.append(role)
            else:
                subprocess.run(
                    [*DOCKER, "rm", identifier], capture_output=True, check=True
                )
        fence(path)
        if actor_errors:
            raise RuntimeError(
                "Actors failed; containers and histories preserved: "
                + ", ".join(actor_errors)
            )
    save(case / "publication.json", publication_complete(case))
    phase(kind + ":verify")
    try:
        # Native batch timeout is five seconds; allow one bounded drain window.
        time.sleep(6)
        verify(fixture)
        if prior:
            verify(prior)
        passed = True
    finally:
        storage(case / "after")
        save(
            case / "status.json",
            {
                "passed": passed,
                "lossless_otlp": False,
                "scope": "Bounded native logical telemetry projection and ACK reconciliation",
            },
        )
        print(case)
