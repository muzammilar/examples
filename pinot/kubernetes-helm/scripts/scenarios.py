"""Finite versioned ingestion, exact latest-row checks and owned worker failure."""

import hashlib
import json
import os
import subprocess
import sys
import time
from pods import (
    ROOT,
    RESULTS,
    WORKER,
    WORKERS,
    owner,
    kube,
    run,
    save,
    pod,
    finish,
    workload,
)
from deployment import images


def source_proof():
    digest = hashlib.sha256()
    for path in sorted((RESULTS / "cases").glob("*/*")):
        if path.name not in ("fixture.json", "producer.jsonl", "case-status.json"):
            continue
        digest.update(str(path.relative_to(RESULTS)).encode())
        with path.open("rb") as file:
            for block in iter(lambda: file.read(1024 * 1024), b""):
                digest.update(block)
    return digest.hexdigest()


def verify_all():
    cases = sorted((RESULTS / "cases").glob("*/fixture.json"))
    if not cases:
        raise RuntimeError("No completed source corpus")
    for path in cases:
        status = json.loads((path.parent / "case-status.json").read_text())
        if not status["passed"]:
            raise RuntimeError("Failed source case blocks qualification/teardown")
        print(workload("verify", path.parent.name))
    return source_proof()


def wait_file(path, actor, seconds=180):
    end = time.monotonic() + seconds
    while not path.exists():
        state = json.loads(
            kube("get", "pod", actor, "-o", "json", capture_output=True).stdout
        )
        if state["status"]["phase"] in ("Succeeded", "Failed"):
            raise RuntimeError(f"Actor {actor} exited before {path.name}")
        if time.monotonic() > end:
            raise TimeoutError(f"Missing native witness {path}")
        time.sleep(0.2)


def redundancy(name):
    directory = RESULTS / "cases" / name
    end = time.monotonic() + 180
    while True:
        workload("topology", name)
        external = json.loads(
            sorted(directory.glob("externalview-*.json"))[-1].read_text()
        ).get("REALTIME", {})
        inventory = json.loads(
            sorted(directory.glob("instances-*.json"))[-1].read_text()
        )["instances"]
        expected = {value for value in inventory if value.startswith("Server_")}
        if (
            len(expected) == 3
            and external
            and all(
                set(copies) == expected
                and all(state in ("ONLINE", "CONSUMING") for state in copies.values())
                for copies in external.values()
            )
        ):
            return {
                "segments": len(external),
                "copies_per_segment": 3,
                "native_instances": sorted(expected),
                "at_ns": time.time_ns(),
            }
        if time.monotonic() > end:
            raise TimeoutError("Native three-copy assignment did not recover")
        time.sleep(2)


def snapshot():
    pods = json.loads(kube("get", "pods", "-o", "json", capture_output=True).stdout)[
        "items"
    ]
    result = {}
    for item in pods:
        if item["status"]["phase"] != "Running" or item["metadata"]["name"].startswith(
            ("tool-", "producer-", "reader-", "topic-")
        ):
            continue
        name = item["metadata"]["name"]
        values = {
            "pod_uid": item["metadata"]["uid"],
            "node": item["spec"]["nodeName"],
            "resources": item["spec"]["containers"][0].get("resources", {}),
            "container_epoch": container_epoch(item),
        }
        for file in ["cpu.stat", "memory.current", "memory.peak", "io.stat"]:
            values[file] = kube(
                "exec", name, "--", "cat", "/sys/fs/cgroup/" + file, capture_output=True
            ).stdout
        component = item["metadata"].get("labels", {}).get("component")
        directories = {
            "server": ["/var/pinot/server/data"],
            "controller": ["/var/pinot/controller/data"],
            "zookeeper": ["/data", "/datalog"],
        }.get(component, [])
        if item["metadata"].get("labels", {}).get("app") == "kafka":
            directories = ["/var/lib/kafka/data"]
        if directories:
            values["allocated_kib"] = kube(
                "exec",
                name,
                "--",
                "du",
                "-sk",
                *directories,
                capture_output=True,
            ).stdout
        current = json.loads(
            kube("get", "pod", name, "-o", "json", capture_output=True).stdout
        )
        if container_epoch(current) != values["container_epoch"]:
            raise RuntimeError("Native container restarted during counter snapshot")
        result[name] = values
    return {"at_ns": time.time_ns(), "actors": result}


def container_epoch(item):
    statuses = item["status"]["containerStatuses"]
    if (
        len(statuses) != 1
        or not statuses[0].get("containerID")
        or not statuses[0].get("state", {}).get("running", {}).get("startedAt")
    ):
        raise RuntimeError(
            "Expected one running native container with an explicit counter epoch"
        )
    state = statuses[0]
    return {
        "pod_uid": item["metadata"]["uid"],
        "container_id": state["containerID"],
        "restart_count": state["restartCount"],
        "started_at": state["state"]["running"]["startedAt"],
    }


def topic(fixture):
    name = "topic-" + fixture["run"]
    pod(
        name,
        [
            "--bootstrap-server",
            "kafka:9092",
            "--create",
            "--topic",
            fixture["topic"],
            "--partitions",
            "3",
            "--replication-factor",
            "1",
        ],
        extra_env={"KAFKA_HEAP_OPTS": "-Xms64m -Xmx256m"},
        image=images()["kafka"],
        command=["/opt/kafka/bin/kafka-topics.sh"],
    )
    finish(name)
    kube("delete", "pod", name, "--wait=true", capture_output=True)


def outage_acknowledgements(journal, start_ns, end_ns):
    batches = events = 0
    with journal.open() as file:
        for line in file:
            # A partial final write is not a durable source acknowledgement.
            if not line.endswith("\n"):
                break
            record = json.loads(line)
            if record["outcome"] == "ack" and start_ns <= record["at_ns"] < end_ns:
                batches += 1
                events += len(record["events"])
    if events == 0:
        raise RuntimeError("No durable source ACK progress during the worker outage")
    return {
        "outage_started_ns": start_ns,
        "observed_before_return_ns": end_ns,
        "acknowledged_batches": batches,
        "acknowledged_events": events,
    }


def trial(kind, rows, batch):
    if kind == "worker-loss" and rows <= batch:
        raise ValueError("Worker-loss input must exceed the first gated batch")
    owner()
    free = (
        int(
            run(["docker", "exec", WORKER, "df", "-Pk", "/var"], capture_output=True)
            .stdout.splitlines()[1]
            .split()[3]
        )
        * 1024
    )
    required = 8 * 1024**3 + rows * 8192
    if free < required:
        raise RuntimeError(
            f"Insufficient shared-VM disk reserve before source input: {free} available, {required} required"
        )
    name = workload("init", str(rows))
    directory = RESULTS / "cases" / name
    fixture = json.loads((directory / "fixture.json").read_text())
    producer, reader = "producer-" + name, "reader-" + name
    paused = None
    sampler = None
    try:
        topic(fixture)
        workload("setup", name)
        docker_environment = json.loads(
            run(
                ["docker", "info", "--format", "{{json .}}"], capture_output=True
            ).stdout
        )
        save(
            f"environment-{name}.json",
            {
                "nodes": json.loads(
                    kube("get", "nodes", "-o", "json", capture_output=True).stdout
                ),
                "contract": json.loads(
                    (ROOT / "config/backend-contract.json").read_text()
                ),
                "docker_vm": {
                    key: docker_environment.get(key)
                    for key in [
                        "NCPU",
                        "MemTotal",
                        "KernelVersion",
                        "OperatingSystem",
                        "ServerVersion",
                        "Driver",
                    ]
                },
                "node_tunables": {
                    node: run(
                        [
                            "docker",
                            "exec",
                            node,
                            "sh",
                            "-ec",
                            "cat /proc/sys/fs/aio-max-nr /proc/sys/fs/file-max; uname -r; df -Pk /var",
                        ],
                        capture_output=True,
                    ).stdout
                    for node in WORKERS
                },
                "images": images(),
                "batch_entities": batch,
                "pause_ms": 0,
                "cotenancy": "Only this owned kind lab, its live reader/controller/sampler and retained earlier tables; one physical Docker VM",
                "at_ns": time.time_ns(),
            },
        )
        before = snapshot()
        sampler = subprocess.Popen([sys.executable, "scripts/measure.py", name])
        if kind == "healthy":
            # Start the reader before timing; missing source journal is an
            # explicit supported idle state in the native Go reader.
            pod(reader, ["watch", name])
            kube("wait", "--for=condition=Ready", "pod/" + reader, "--timeout=120s")
            (directory / "release-producer").touch()
        pod(
            producer,
            ["produce", name],
            extra_env={"PRODUCER_BATCH_ROWS": str(batch), "PRODUCER_PAUSE_MS": "0"},
        )
        wait_file(directory / "producer-ready.json", producer)
        if kind == "worker-loss":
            pod(reader, ["watch", name])
            wait_file(directory / "reader-ready.json", reader)
            initial = redundancy(name)
            servers = json.loads(
                kube(
                    "get",
                    "pods",
                    "-l",
                    "component=server",
                    "-o",
                    "json",
                    capture_output=True,
                ).stdout
            )["items"]
            target = next(
                item["spec"]["nodeName"]
                for item in servers
                if item["spec"]["nodeName"] != WORKER
            )
            dependencies = json.loads(
                kube("get", "pods", "-o", "json", capture_output=True).stdout
            )["items"]
            if any(
                item["spec"].get("nodeName") == target
                and item["metadata"].get("labels", {}).get("component") != "server"
                for item in dependencies
            ):
                raise RuntimeError("Target worker contains another required role")
            run(["docker", "pause", target])
            paused = target
            native_state = json.loads(
                run(["docker", "inspect", target], capture_output=True).stdout
            )[0]["State"]
            if not native_state["Paused"]:
                raise RuntimeError(
                    "Owned worker did not enter the confirmed paused state"
                )
            began = time.monotonic()
            outage_started_ns = time.time_ns()
            save(
                f"fault-{name}.json",
                {
                    "worker": target,
                    "initial": initial,
                    "at_ns": outage_started_ns,
                    "state": native_state,
                },
            )
            (directory / "release-producer").touch()
        finish(producer)
        kube("delete", "pod", producer, "--wait=true", capture_output=True)
        if paused:
            workload("verify", name)
            save(
                f"verified-during-outage-{name}.json",
                {"passed": True, "at_ns": time.time_ns()},
            )
            while time.monotonic() - began < 45:
                time.sleep(0.5)
            save(
                f"source-progress-{name}.json",
                outage_acknowledgements(
                    directory / "producer.jsonl", outage_started_ns, time.time_ns()
                ),
            )
            run(["docker", "unpause", paused])
            paused = None
        final = redundancy(name)
        workload("verify", name)
        workload("benchmark", name)
        (directory / "stop-reader").touch()
        finish(reader)
        kube("delete", "pod", reader, "--wait=true", capture_output=True)
        after = snapshot()
        save(
            f"trial-{name}.json",
            {
                "run": name,
                "kind": kind,
                "rows": rows,
                "batch_entities": batch,
                "before": before,
                "after": after,
                "redundancy": final,
            },
        )
        with (directory / "case-status.json").open("x") as file:
            json.dump(
                {"passed": True, "kind": kind, "rows": rows, "batch_entities": batch},
                file,
                indent=2,
            )
        return name
    except BaseException as error:
        with (directory / "case-status.json").open("x") as file:
            json.dump(
                {"passed": False, "kind": kind, "error": str(error)}, file, indent=2
            )
        raise
    finally:
        if paused:
            run(["docker", "unpause", paused])
        (directory / "release-producer").touch()
        (directory / "stop-reader").touch()
        if sampler:
            sampler.terminate()
            sampler.wait(timeout=30)


def benchmark():
    verify_all()
    for _ in range(int(os.environ.get("REPEATS", "3"))):
        for rows, batch in [
            (int(os.environ.get("SMALL_ROWS", "1000")), 1),
            (int(os.environ.get("SMALL_ROWS", "1000")), 128),
            (int(os.environ.get("ROWS", "100000")), 128),
        ]:
            trial("healthy", rows, batch)
