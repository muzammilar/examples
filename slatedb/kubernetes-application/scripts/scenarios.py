"""Bounded benchmark and recovery scenarios, using native durable witnesses."""

import json
import hashlib
import os
import subprocess
import sys
import time
from pods import (
    ROOT,
    RESULTS,
    WORKER,
    SECOND,
    owner,
    kube,
    run,
    pod,
    finish,
    save,
    workload,
    verify_all,
)


def wait_file(path, actor=None, seconds=180):
    end = time.monotonic() + seconds
    while not path.exists():
        if actor:
            state = json.loads(
                kube("get", "pod", actor, "-o", "json", capture_output=True).stdout
            )
            if state["status"]["phase"] in ("Failed", "Succeeded"):
                raise RuntimeError(f"Actor {actor} exited before {path.name}")
        if time.monotonic() > end:
            raise TimeoutError(f"Missing native witness {path}; preserve the lab")
        time.sleep(0.2)


def backend_counter_epoch():
    state = json.loads(
        kube("get", "pod", "object-store-0", "-o", "json", capture_output=True).stdout
    )
    containers = [
        container
        for container in state["status"]["containerStatuses"]
        if container["name"] == "object-store"
    ]
    if len(containers) != 1:
        raise RuntimeError("Expected one native object-store container status")
    container = containers[0]
    return {
        "pod_uid": state["metadata"]["uid"],
        "container_id": container["containerID"],
        "started_at": container["state"]["running"]["startedAt"],
        "restart_count": container["restartCount"],
    }


def snapshot():
    values = {"counter_epoch": backend_counter_epoch()}
    for name in ["cpu.stat", "memory.current", "memory.peak", "io.stat"]:
        values[name] = kube(
            "exec",
            "object-store-0",
            "--",
            "cat",
            "/sys/fs/cgroup/" + name,
            capture_output=True,
        ).stdout
    values["allocated_kib"] = kube(
        "exec", "object-store-0", "--", "du", "-sk", "/data", capture_output=True
    ).stdout
    values["at_ns"] = time.time_ns()
    values["counter_epoch_after_capture"] = backend_counter_epoch()
    return values


def actor_exit(name, directory, role):
    finish(name)
    state = json.loads(
        kube("get", "pod", name, "-o", "json", capture_output=True).stdout
    )
    ended = state["status"]["containerStatuses"][0]["state"]["terminated"]
    result = {
        "ExitCode": ended["exitCode"],
        "OOMKilled": ended.get("reason") == "OOMKilled",
        "Running": False,
        "native_pod_uid": state["metadata"]["uid"],
    }
    with (directory / f"{role}-exit.json").open("x") as file:
        json.dump(result, file)
    kube("delete", "pod", name, "--wait=true", capture_output=True)


def workload_source_identity():
    """Compare actual cached workload images on both workers before input/timing."""
    expected = None
    for node in (WORKER, SECOND):
        name = "source-" + str(time.time_ns())
        pod(name, ["source"], node)
        manifest = finish(name)
        if not manifest.strip():
            raise RuntimeError(
                "Workload image returned an empty embedded source manifest"
            )
        canonical = manifest.rstrip("\n") + "\n"
        observed = hashlib.sha256(canonical.encode()).hexdigest()
        if expected is not None and observed != expected:
            raise RuntimeError("Workload source manifests differ between owned workers")
        expected = observed
        kube("delete", "pod", name, "--wait=true", capture_output=True)
    return expected


def trial(rows, batch, kind="healthy"):
    owner()
    available = (
        int(
            kube(
                "exec",
                "object-store-0",
                "--",
                "df",
                "-Pk",
                "/data",
                capture_output=True,
            )
            .stdout.splitlines()[1]
            .split()[3]
        )
        * 1024
    )
    if available < 8 * 1024**3 + rows * 1024 * 3:
        raise RuntimeError(
            "Insufficient shared-VM disk reserve; no source input started"
        )
    workload_source = workload_source_identity()
    name = workload("init", str(rows), "1024", str(batch))
    directory = RESULTS / "cases" / name
    environment = {
        "nodes": json.loads(
            kube("get", "nodes", "-o", "json", capture_output=True).stdout
        ),
        "docker": json.loads(
            run(
                ["docker", "info", "--format", "{{json .}}"], capture_output=True
            ).stdout
        ),
        "contract": json.loads((ROOT / "config/backend-contract.json").read_text()),
        "workload_source_manifest_sha256": workload_source,
        "backend": json.loads(
            kube(
                "get", "pod", "object-store-0", "-o", "json", capture_output=True
            ).stdout
        ),
        "cotenancy": "Only this owned kind lab; independent reader/controller/sampler active; prior case prefixes retained. One shared Docker VM, no independent hosts.",
        "at_ns": time.time_ns(),
    }
    save(f"environment-{name}.json", environment)
    print(
        json.dumps(
            {
                "environment_header": name,
                "rows": rows,
                "batch": batch,
                "workload_source_manifest_sha256": workload_source,
                "at_ns": environment["at_ns"],
            }
        ),
        flush=True,
    )
    writer, reader, successor = [
        role + "-" + name for role in ("writer", "reader", "successor")
    ]
    before = snapshot()
    sampler = subprocess.Popen([sys.executable, "scripts/measure.py", name])
    paused = False
    try:
        pod(writer, ["writer", name, "a", "stay"], SECOND)
        wait_file(directory / "opened-a.json", writer)
        pod(reader, ["watch", name], WORKER)
        wait_file(directory / "reader-visible.json", reader)
        if kind == "fencing":
            if (directory / "done-a.json").exists():
                raise RuntimeError("Original writer exhausted before the fault")
            run(["docker", "pause", SECOND])
            paused = True
            save(
                f"fault-{name}.json",
                {
                    "type": "whole owned writer worker paused",
                    "node": SECOND,
                    "at_ns": time.time_ns(),
                    "native_state": json.loads(
                        run(["docker", "inspect", SECOND], capture_output=True).stdout
                    )[0]["State"],
                },
            )
            pod(successor, ["writer", name, "b", "stay"], WORKER)
            wait_file(directory / "opened-b.json", successor)
            (directory / "expect-fenced-a").touch()
            run(["docker", "unpause", SECOND])
            paused = False
            actor_exit(writer, directory, "writer-a")
            wait_file(directory / "done-b.json")
            wait_file(directory / "reader-b-visible.json")
            (directory / "stop-b").touch()
            actor_exit(successor, directory, "writer-b")
        else:
            wait_file(directory / "done-a.json")
            (directory / "stop-a").touch()
            actor_exit(writer, directory, "writer-a")
        (directory / "stop-reader").touch()
        actor_exit(reader, directory, "live-reader")
        print(workload("finalize", name, kind))
        stats = json.loads(workload("stats", name))
        backend = json.loads(
            kube(
                "get", "pod", "object-store-0", "-o", "json", capture_output=True
            ).stdout
        )
        save(
            f"trial-{name}.json",
            {
                "run": name,
                "kind": kind,
                "rows": rows,
                "batch": batch,
                "workload_source_manifest_sha256": workload_source,
                "before": before,
                "after": snapshot(),
                "objects": stats,
                "backend_pod_uid": backend["metadata"]["uid"],
                "backend_args": backend["spec"]["containers"][0]["args"],
            },
        )
        return name
    except BaseException as error:
        save(
            f"failure-{name}.json",
            {"run": name, "error": str(error), "at_ns": time.time_ns()},
        )
        raise
    finally:
        if paused:
            run(["docker", "unpause", SECOND])
        sampler.terminate()
        sampler.wait(timeout=30)
        for role in ["a", "b", "reader"]:
            (directory / f"stop-{role}").touch()


def reconcile_pre_input():
    """Preserve a failed DB open that has no invoked user-data operations."""
    owner()
    name = os.environ["RUN"]
    if not name.startswith("run-") or not name[4:].isdigit():
        raise ValueError("Expected an existing run identifier")
    directory = RESULTS / "cases" / name
    if (directory / "a.jsonl").stat().st_size or (directory / "opened-a.json").exists():
        raise RuntimeError(
            "Not a pre-input failure; reconcile every invoked/ACKed body"
        )
    state = json.loads(
        kube("get", "pod", "writer-" + name, "-o", "json", capture_output=True).stdout
    )
    if state["status"]["phase"] != "Failed":
        raise RuntimeError("Writer has not actually failed")
    save(f"pre-input-pod-{name}.json", state)
    (RESULTS / f"pre-input-pod-{name}.log").write_text(
        kube("logs", "writer-" + name, capture_output=True).stdout
    )
    with (directory / "case-status.json").open("x") as file:
        json.dump(
            {
                "passed": False,
                "pre_input_failure": True,
                "acknowledged": 0,
                "invoked_user_mutations": 0,
                "scope": "Native manifest initialization failed before database open; empty source journal preserved. Not a passing benchmark.",
            },
            file,
            indent=2,
        )


def execute(action):
    owner()
    verify_all()
    if action == "benchmark":
        # Small batch comparison plus a representative bulk workload; same rows
        # within each comparison. Do not compare unlike dataset sizes as rivals.
        for _ in range(3):
            for rows, batch in [
                (1000, 1),
                (1000, 128),
                (
                    int(os.environ.get("ROWS", "100000")),
                    int(os.environ.get("BATCH_SIZE", "128")),
                ),
            ]:
                trial(rows, batch)
    elif action == "failover":
        trial(
            int(os.environ.get("ROWS", "100000")),
            int(os.environ.get("BATCH_SIZE", "128")),
            "fencing",
        )
    elif action == "backend-restart":
        before = json.loads(
            kube(
                "get", "pod", "object-store-0", "-o", "json", capture_output=True
            ).stdout
        )
        kube("delete", "pod", "object-store-0", "--wait=true")
        kube("rollout", "status", "statefulset/object-store", "--timeout=180s")
        after = json.loads(
            kube(
                "get", "pod", "object-store-0", "-o", "json", capture_output=True
            ).stdout
        )
        if before["metadata"]["uid"] == after["metadata"]["uid"]:
            raise RuntimeError("No actual backend Pod replacement")
        verify_all()
        save(
            f"backend-restart-{time.time_ns()}.json",
            {
                "old_uid": before["metadata"]["uid"],
                "new_uid": after["metadata"]["uid"],
                "scope": "Quiescent retained-PVC restart and complete exact readback, not live backend outage availability",
            },
        )
