"""Native commands and ownership for this example only."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import time

ROOT = Path(__file__).resolve().parents[1]
PROJECT = "obs-greptime-victoria-single"
COMPOSE = ["docker", "compose", "--project-name", PROJECT]
os.environ.setdefault("LAB_UID", str(os.getuid()))
BACKENDS = {"greptime": ["greptime"], "victoria": ["vmetrics", "vlogs"]}


def command(*args, check=True, timeout=600):
    result = subprocess.run(
        [*COMPOSE, *args], cwd=ROOT, text=True, capture_output=True, timeout=timeout
    )
    if check and result.returncode:
        raise RuntimeError(result.stdout + "\n" + result.stderr)
    return result


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    pending = path.with_suffix(path.suffix + ".next")
    with pending.open("w") as stream:
        json.dump(value, stream, indent=2)
        stream.write("\n")
        stream.flush()
        os.fsync(stream.fileno())
    pending.replace(path)


def phase(value):
    pending = ROOT / "results/phase.next"
    pending.write_text(value)
    pending.replace(ROOT / "results/phase")


def owned(role, *, required=True):
    identifier = command("ps", "--all", "--quiet", role).stdout.strip()
    if not identifier and not required:
        return None
    if not identifier or "\n" in identifier:
        raise RuntimeError("Expected one owned " + role)
    (value,) = json.loads(
        subprocess.check_output(["docker", "inspect", identifier], text=True)
    )
    labels = value["Config"]["Labels"]
    if (
        labels.get("com.docker.compose.project") != PROJECT
        or labels.get("com.docker.compose.service") != role
        or labels.get("com.docker.compose.project.working_dir") != str(ROOT)
    ):
        raise RuntimeError("Foreign container")
    return value


def workload(*args, check=True):
    return command(
        "run",
        "--rm",
        "--no-deps",
        "telemetry-workload",
        *args,
        check=check,
        timeout=900,
    )


def assert_source(path):
    source = (ROOT / "telemetry-workload").resolve(strict=True)
    expected = {
        p.name: hashlib.sha256(p.read_bytes()).hexdigest()
        for pattern in ["*.go", "*.yaml"]
        for p in source.glob(pattern)
    }
    for name in ["go.mod", "go.sum"]:
        expected[name] = hashlib.sha256((source / name).read_bytes()).hexdigest()
    result = workload("--mode=manifest")
    (path / "manifest-tool.log").write_text(result.stderr)
    text = result.stdout
    observed = {line.split()[1]: line.split()[0] for line in text.splitlines()}
    if observed != expected:
        raise RuntimeError("Rebuild workload: native manifest differs from checkout")
    save(path / "source-manifest.json", expected)


def select_backend(name, path):
    from witness_gate import preflight, run

    preflight()
    phase(name + ":backend-selection")
    if name not in BACKENDS:
        raise ValueError("Invalid backend")
    for roles in BACKENDS.values():
        for role in roles:
            owner = owned(role, required=False)
            if owner is not None:
                run(
                    "storage-admission",
                    request={
                        "mode": "data-mount",
                        "role": role,
                        "mounts": owner["Mounts"],
                    },
                )
    available = set(
        subprocess.check_output(
            ["docker", "volume", "ls", "--format", "{{.Name}}"], text=True
        ).splitlines()
    )
    for role in BACKENDS[name]:
        volume = f"{PROJECT}_{role}"
        if volume in available:
            verify_data_volume(role, volume)
    for rival, roles in BACKENDS.items():
        if rival != name:
            command("stop", *roles)
    command("up", "--detach", *BACKENDS[name])
    until = time.monotonic() + 120
    while time.monotonic() < until:
        check = workload("--mode=health", "--backend=" + name, check=False)
        with (path / (name + "-health-tools.log")).open("a") as stream:
            stream.write(check.stdout + "\n" + check.stderr + "\n")
        if check.returncode == 0:
            break
        time.sleep(2)
    else:
        raise RuntimeError("Backend did not become healthy: " + check.stderr)
    snapshots = {}
    for role in BACKENDS[name]:
        value = owned(role)
        snapshots[role] = {
            "id": value["Id"],
            "image": value["Config"]["Image"],
            "memory_limit": value["HostConfig"]["Memory"],
            "nano_cpus": value["HostConfig"]["NanoCpus"],
            "cpuset_cpus": value["HostConfig"].get("CpusetCpus", ""),
            "cpuset_mems": value["HostConfig"].get("CpusetMems", ""),
            "mounts": value["Mounts"],
            "started_at": value["State"]["StartedAt"],
        }
    run(
        "storage-admission",
        request={"mode": "budget", "backend": name, "roles": snapshots},
    )
    for rival, roles in BACKENDS.items():
        if rival != name:
            for role in roles:
                identifier = command("ps", "--quiet", role).stdout.strip()
                if identifier:
                    raise RuntimeError("Rival still running: " + role)
    save(path / (name + "-environment.json"), snapshots)


def verify_data_volume(role, volume):
    from witness_gate import run

    inspection = json.loads(
        subprocess.check_output(["docker", "volume", "inspect", volume], text=True)
    )
    run(
        "storage-admission",
        request={"mode": "data-volume", "role": role, "inspection": inspection},
    )


def disk_snapshot(backend, path, label):
    from witness_gate import preflight, run

    preflight()
    measured = {}
    for role in BACKENDS[backend]:
        owner = owned(role)
        volume = run(
            "storage-admission",
            request={"mode": "data-mount", "role": role, "mounts": owner["Mounts"]},
        )
        verify_data_volume(role, volume)
        result = subprocess.run(
            [
                "docker",
                "run",
                "--rm",
                "--pull=never",
                "--network",
                "none",
                "--read-only",
                "--cap-drop",
                "ALL",
                "--cpus",
                ".1",
                "--memory",
                "64m",
                "--user",
                owner["Config"]["User"] or "0",
                "--label",
                "com.docker.compose.project=" + PROJECT,
                "--label",
                "com.docker.compose.service=disk-observer",
                "--mount",
                "type=volume,source=" + volume + ",target=/data,readonly",
                "obs-greptime-victoria-single-workload:local",
                "--mode=disk",
            ],
            text=True,
            capture_output=True,
            timeout=120,
        )
        (path / (role + "-disk-helper-" + label + ".log")).write_text(
            result.stdout + "\n" + result.stderr
        )
        if result.returncode:
            raise RuntimeError("Owned disk snapshot unavailable: " + result.stderr)
        measured[role] = {"volume": volume, "snapshot": json.loads(result.stdout)}
    save(
        path / (backend + "-disk-" + label + ".json"),
        run(
            "storage-admission",
            request={
                "mode": "disks",
                "backend": backend,
                "label": label,
                "capture": measured,
            },
        ),
    )


def native_cgroups(backend, path, label):
    snapshots = {}
    for role in BACKENDS[backend]:
        owned(role)
        values, unavailable = {}, {}
        for counter in ["cpu.stat", "memory.peak", "memory.current", "io.stat"]:
            result = command(
                "exec", "-T", role, "cat", "/sys/fs/cgroup/" + counter, check=False
            )
            if result.returncode:
                unavailable[counter] = {
                    "return_code": result.returncode,
                    "message": (result.stdout + "\n" + result.stderr).strip(),
                }
            else:
                values[counter] = result.stdout.strip()
        snapshots[role] = {"values": values, "unavailable": unavailable}
    save(path / (backend + "-native-cgroup-" + label + ".json"), snapshots)


def running_actors():
    found = []
    for role in ["telemetry-workload", "metrics-writer-reader", "logs-writer-reader"]:
        raw = subprocess.check_output(
            [
                "docker",
                "ps",
                "--quiet",
                "--filter",
                "label=com.docker.compose.project=" + PROJECT,
                "--filter",
                "label=com.docker.compose.service=" + role,
            ],
            text=True,
        )
        found.extend(
            (identifier, role) for identifier in raw.splitlines() if identifier
        )
    return found
