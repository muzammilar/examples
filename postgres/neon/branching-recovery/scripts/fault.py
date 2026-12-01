"""Independent compute/WAL crashes and empty-volume replacement under writes."""

import json
import os
from pathlib import Path
import subprocess
import sys
import time

from live_observer import LiveObserver
from production_observations import require_reporter
from storage_evidence import StorageEvidence

mode = sys.argv[1]
if mode not in ("process", "disk", "compute", "cache"):
    raise ValueError(mode)
project = os.environ["COMPOSE_PROJECT_NAME"]
root = Path("results")
project_root = Path(__file__).absolute().parents[1]
if Path.cwd().resolve() != project_root or any(
    path.is_symlink() for path in (project_root, *project_root.parents)
):
    raise RuntimeError("Run the local fault controller from its owned example")
project_root = str(project_root)
if root.is_symlink() or root.resolve() != Path(project_root) / "results":
    raise RuntimeError("Expected owned regular results directory")
case = mode + "-" + time.strftime("%Y%m%dT%H%M%S", time.gmtime())
target = "compute" if mode in ("compute", "cache") else "sk0"
if mode == "process":
    target = os.environ.get("FAULT_SERVICE", "sk0")
    if target not in ("sk0", "sk1", "sk2"):
        raise ValueError("FAULT_SERVICE must be sk0, sk1 or sk2")
compose = ["docker", "compose", "--profile", "workload"]
reporter_sha = require_reporter()
storage_evidence = StorageEvidence()


def run(*args, capture=False):
    return subprocess.run(
        list(args), check=True, text=True, capture_output=capture, timeout=300
    ).stdout


def tool(action, capture=False):
    return run(*compose, "run", "--rm", "-T", "runner", action, capture=capture)


def journal():
    path = root / ("fault-" + case + ".jsonl")
    return (
        [json.loads(line) for line in path.read_text().split("\n")[:-1]]
        if path.exists()
        else []
    )


def progress(after=0):
    end = time.monotonic() + 180
    while time.monotonic() < end:
        if load.poll() is not None:
            raise RuntimeError("producer exited before recovery")
        if writer_counts(after=after)["progress"] >= 3:
            return
        time.sleep(1)
    raise RuntimeError("no three new acknowledged batches before deadline")


def wal_barrier():
    frozen = storage_evidence.check(
        "freeze",
        ack_lsns=[row["flush_lsn"] for row in journal() if row["stage"] == "ack"],
    )
    deadline = time.monotonic() + 180
    last_error = None
    while time.monotonic() < deadline:
        if load.poll() is not None or observer.process.poll() is not None:
            raise RuntimeError("writer/reader exited before WAL recovery")
        try:
            statuses = json.loads(tool("wal-status", capture=True))
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as error:
            # Read-only polling: an open HTTP port does not mean this timeline
            # has finished native recovery. Keep the independent load running.
            last_error = str(error)
            time.sleep(2)
            continue
        if storage_evidence.check("wal-ready", cutoff=frozen, status=statuses):
            return frozen, statuses
        time.sleep(2)
    raise RuntimeError(
        "three WAL copies did not reach frozen ACK barrier: " + str(last_error)
    )


def container_capture(value):
    labels = value["Config"]["Labels"]
    return {
        "id": value["Id"],
        "name": value["Name"],
        "project": labels.get("com.docker.compose.project", ""),
        "service": labels.get("com.docker.compose.service", ""),
        "root": labels.get("com.docker.compose.project.working_dir", ""),
        "running": value["State"]["Running"],
        "started": value["State"]["StartedAt"],
        "mounts": [
            {
                "name": mount.get("Name", ""),
                "destination": mount["Destination"],
                "writable": mount["RW"],
            }
            for mount in value.get("Mounts", [])
            if mount["Type"] == "volume"
        ],
    }


def volume_capture(value):
    labels = value["Labels"]
    return {
        "name": value["Name"],
        "project": labels.get("com.docker.compose.project", ""),
        "role": labels.get("com.docker.compose.volume", ""),
        "created": value["CreatedAt"],
        "driver": value["Driver"],
    }


def writer_counts(*, after=0, complete=False):
    path = root / ("fault-" + case + ".jsonl")
    return storage_evidence.check(
        "fault-journal",
        journal=path.read_text() if path.exists() else "",
        after=after,
        complete=complete,
    )


def custody(previous=None, *, stage):
    selected = run(*compose, "ps", "-q", target, capture=True).strip()
    ids = (
        [previous["id"], *previous["survivors"]]
        if previous
        else run(*compose, "ps", "-q", capture=True).split()
    )
    if not ids:
        raise RuntimeError("missing Compose member inventory")
    containers = json.loads(run("docker", "inspect", *ids, capture=True))
    info = next(value for value in containers if value["Id"] == selected)
    volume = None
    if mode in ("disk", "cache"):
        destination = "/data" if mode == "disk" else "/var/db/postgres"
        mounted = [
            m
            for m in info["Mounts"]
            if m.get("Destination") == destination and m["Type"] == "volume"
        ]
        if len(mounted) != 1:
            raise RuntimeError("missing exact fault volume")
        value = json.loads(
            run("docker", "volume", "inspect", mounted[0]["Name"], capture=True)
        )[0]
        volume = volume_capture(value)
    request = dict(
        fault_mode=mode,
        project=project,
        root=project_root,
        selected=selected,
        target=target,
        containers=[container_capture(v) for v in containers],
        volume=volume,
    )
    with (root / (case + "-custody-" + stage + ".json")).open("x") as output:
        json.dump(
            {
                "binary_sha256": storage_evidence.expected_checksum,
                "source_sha256": storage_evidence.expected_source,
                "request": request,
            },
            output,
        )
        output.write("\n")
        output.flush()
        os.fsync(output.fileno())
    directory = os.open(root, os.O_RDONLY)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)
    proof = storage_evidence.check("fault-admit", **request)
    return proof, volume


admission, volume_identity = custody(stage="before")
container, volume, survivors = (
    admission["id"],
    admission["volume"],
    admission["survivors"],
)


def cleanup(primary):
    def close_writer():
        if load is None or load.poll() is not None:
            return
        (root / ("stop-" + case)).touch()
        try:
            load.wait(timeout=30)
        except subprocess.TimeoutExpired:
            subprocess.run(["docker", "stop", "--timeout", "5", load_name], check=False)
            load.wait(timeout=30)

    def diagnostics():
        with (root / (case + "-diagnostics.log")).open("w") as output:
            subprocess.run(
                [*compose, "logs", "--tail", "80", target],
                stdout=output,
                stderr=subprocess.STDOUT,
                timeout=30,
                check=False,
            )

    failures = []
    for action in (
        observer.close,
        close_writer,
        diagnostics,
        lambda: log.close() if log else None,
    ):
        try:
            action()
        except BaseException as error:
            failures.append(error)
    if primary is not None:
        for error in failures:
            primary.add_note("Fault cleanup failed: " + repr(error))
    elif failures:
        raise failures[0]


observer = LiveObserver(
    case,
    [*compose, "run", "--rm", "-e", "FAULT_CASE=" + case, "observer", "watch"],
    reporter_sha=reporter_sha,
)

load = None
log = None
load_name = project + "-fault-" + case
try:
    log = (root / (case + "-load.log")).open("w")
    load = subprocess.Popen(
        [
            *compose,
            "run",
            "--rm",
            "--name",
            load_name,
            "-e",
            "FAULT_CASE=" + case,
            "runner",
            "churn",
        ],
        stdout=log,
        stderr=subprocess.STDOUT,
    )
    progress()
    observer.progress()
    before_lsn, before_wal = wal_barrier()
    observer.mark("outage")
    began = time.monotonic()
    current, current_volume = custody(admission, stage="prefault")
    if current != admission or current_volume != volume_identity:
        raise RuntimeError("fault custody changed before mutation")
    run("docker", "kill", "--signal", "SIGKILL", container)
    if mode in ("disk", "cache"):
        run("docker", "rm", "--force", container)
        value = json.loads(run("docker", "volume", "inspect", volume, capture=True))[0]
        current_volume = volume_capture(value)
        if current_volume != volume_identity:
            raise RuntimeError("fault volume changed before removal")
        run("docker", "volume", "rm", volume)
    injected = time.time()
    time.sleep(30)
    if target.startswith("sk"):
        progress(after=injected)
    observer.mark("recovery")
    run(*compose, "up", "--detach", "--wait", "--wait-timeout", "180", target)
    if mode == "disk":
        tool("recover-wal")
    progress(after=time.time())
    frozen_lsn, statuses = wal_barrier()
    recovered = time.monotonic() - began
    progress(after=time.time())
    observer.mark("after")
    observer.progress()
    (root / ("stop-" + case)).touch()
    if load.wait(timeout=60) != 0:
        raise RuntimeError("producer failed")
    observations = observer.finish()
    tool("verify-recovery")
    tool("verify")
    after_survivors = json.loads(run("docker", "inspect", *survivors, capture=True))
    storage_evidence.check(
        "fault-survivors",
        expected=survivors,
        project=project,
        root=project_root,
        containers=[container_capture(value) for value in after_survivors],
    )
    restored, restored_volume = custody(stage="recovered")
    storage_evidence.check(
        "fault-recovered",
        fault_mode=mode,
        before=admission,
        after=restored,
        before_volume=volume_identity,
        after_volume=restored_volume,
    )
    result = storage_evidence.check(
        "fault-report",
        fault_mode=mode,
        case=case,
        observations=observations,
        target=target,
        survivors=survivors,
        volume=volume,
        recovered=recovered,
        final_seconds=time.monotonic() - began,
        statuses=statuses,
        before_wal=before_wal,
        before_lsn=before_lsn,
        frozen_lsn=frozen_lsn,
        reconciliation=json.loads((root / "recovery-history.json").read_text()),
        journal=(root / ("fault-" + case + ".jsonl")).read_text(),
    )
    (root / (case + "-result.json")).write_text(json.dumps(result, indent=2) + "\n")
finally:
    cleanup(sys.exc_info()[1])
