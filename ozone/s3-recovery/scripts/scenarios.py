"""Ozone scenarios: example-owned local lab."""

import json
import os
import subprocess
import time
from compose_lab import (
    PROJECT,
    RESULTS,
    command,
    compose,
    inspect,
    no_actors,
    owner,
    save,
    workload,
)
from evidence import records
from topology import (
    choose_datanode,
    protected_container,
    wait_closed_copies,
    wait_om_roles,
)


def wait_file(path, actor=None, seconds=180):
    deadline = time.monotonic() + seconds
    while not path.exists():
        if actor and not inspect(actor)["State"]["Running"]:
            raise RuntimeError(f"Actor exited before {path.name}: {actor}")
        if time.monotonic() > deadline:
            raise TimeoutError(f"Waiting for {path}")
        time.sleep(0.2)


def actor_start(run, role, mode, *args):
    return compose(
        "run",
        "--detach",
        "--no-deps",
        "--name",
        f"{PROJECT}-{run}-{role}",
        role,
        mode,
        run,
        *args,
        capture=True,
    ).stdout.strip()


def actor_finish(directory, cid, role):
    deadline = time.monotonic() + 240
    while inspect(cid)["State"]["Running"]:
        if time.monotonic() > deadline:
            raise TimeoutError(
                f"Actor {role} exceeded deadline; preserve ambiguous effects"
            )
        time.sleep(0.2)
    state = inspect(cid)["State"]
    logs = command(["docker", "logs", cid], capture=True)
    (directory / f"{role}.log").write_text(logs.stdout + logs.stderr)
    save(directory / f"{role}-exit.json", state)
    if state["ExitCode"] != 0 or state["OOMKilled"]:
        raise RuntimeError(f"Actor {role} failed; retained container {cid}")
    command(["docker", "rm", cid], capture=True)


def scenario(kind, objects):
    owner()
    no_actors()
    if kind != "healthy" and objects < 256:
        raise RuntimeError("Fault workload ceiling must be at least 256 objects")
    payload = int(os.environ.get("PAYLOAD_BYTES", "262144"))
    free = (
        int(
            compose("exec", "-T", "dn1", "df", "-Pk", "/data", capture=True)
            .stdout.splitlines()[1]
            .split()[3]
        )
        * 1024
    )
    required = 4 * 1024**3 + objects * payload * 6 + 30 * 1024**2 * 6
    if free < required:
        raise RuntimeError(
            f"Insufficient disk reserve: {free} available, {required} required; no input started"
        )
    protected = protected_container() if kind == "datanode-loss" else None
    run = workload("init", str(objects), str(payload))
    directory = RESULTS / "cases" / run
    actors = []
    sampler = None
    stopped = None
    fault = None
    try:
        (RESULTS / "phase").write_text(f"{kind}:publish")
        disk = (directory / "disk-samples.tsv").open("x")
        sampler = subprocess.Popen(["bash", "scripts/sample-disk.sh"], stdout=disk)
        disk.close()
        writer = actor_start(
            run, "writer", "writer", "5" if kind == "healthy" else "250"
        )
        actors.append(writer)
        wait_file(directory / "writer-ready.json", writer)
        reader = actor_start(run, "live-reader", "watch")
        actors.append(reader)
        wait_file(directory / "reader-ready.json", reader)
        if kind != "healthy":
            if kind == "om-failover":
                initial = wait_om_roles(directory)
                role = initial["leader"]
                fault = {"role": role, "initial_om": initial}
            else:
                container_id, before = protected
                role, target_id, fault = choose_datanode(run, container_id, before)
                fault["role"] = role
            cid = owner()[role]
            fault["injected_at_ns"] = time.time_ns()
            command(["docker", "kill", cid], capture=True)
            stopped = role
            started = time.monotonic()
            fault["state"] = inspect(cid)["State"]
            if fault["state"]["Running"] or fault["state"]["OOMKilled"]:
                raise RuntimeError(
                    "Fault did not establish an intentional stopped member"
                )
            save(directory / "fault.json", fault)
            (RESULTS / "phase").write_text(f"{kind}:outage")
        (directory / "release-writer").touch()
        if kind != "healthy":
            if kind == "om-failover":
                replacement = wait_om_roles(directory, excluded=role)
                if replacement["leader"] == role:
                    raise RuntimeError("No independent replacement OM leader")
                save(directory / "replacement-om.json", replacement)
            else:
                repaired = wait_closed_copies(
                    directory, container_id, excluded=target_id
                )
                if not set(repaired["healthy_closed_ids"]) - set(
                    before["healthy_closed_ids"]
                ):
                    raise RuntimeError(
                        "No new replica was built on surviving spare capacity"
                    )
                save(directory / "repaired-while-target-down.json", repaired)
            while time.monotonic() - started < 45:
                time.sleep(0.5)
            if inspect(cid)["State"]["Running"]:
                raise RuntimeError("Original member resumed before outage verification")
            workload("verify", (RESULTS / "control-case").read_text().strip())
            save(
                directory / "control-verified-during-outage.json",
                {"passed": True, "at_ns": time.time_ns()},
            )
            (RESULTS / "phase").write_text(f"{kind}:rejoin")
            compose("start", role)
            stopped = None
            restart = {
                "requested_at_ns": time.time_ns(),
                "state": inspect(cid)["State"],
            }
            save(directory / "restarted-member.json", restart)
            if kind == "om-failover":
                recovered = wait_om_roles(directory)
            else:
                recovered = wait_closed_copies(directory, container_id)
            save(directory / "recovered-membership.json", recovered)
            if not inspect(writer)["State"]["Running"]:
                raise RuntimeError(
                    "Writer ceiling exhausted before recovery; setup requires a larger bounded ceiling"
                )
            (directory / "stop-writer").touch()
        actor_finish(directory, writer, "writer")
        actors.remove(writer)
        done = json.loads((directory / "writer-done.json").read_text())
        if kind == "healthy":
            if done["ambiguous"] or done["acknowledged"] != objects:
                raise RuntimeError("Healthy source publication had failures/ambiguity")
            workload("multipart", run)
        else:
            if done["acknowledged"] / done["attempted"] < 0.95:
                raise RuntimeError(
                    "Source successful acknowledgement rate below declared 0.95"
                )
            in_outage = [
                row
                for row in records(directory)
                if row["outcome"] == "ack"
                and fault["injected_at_ns"] <= row["at_ns"] < restart["requested_at_ns"]
            ]
            if not in_outage:
                raise RuntimeError("No source progress while original member was down")
            save(
                directory / "source-progress.json",
                {
                    "acknowledged_during_outage": len(in_outage),
                    "attempted": done["attempted"],
                    "acknowledged": done["acknowledged"],
                    "ambiguous": done["ambiguous"],
                },
            )
        (RESULTS / "phase").write_text(f"{kind}:verify")
        workload("verify", run)
        if kind != "healthy":
            workload("verify", (RESULTS / "control-case").read_text().strip())
        (directory / "stop-reader").touch()
        actor_finish(directory, reader, "live-reader")
        actors.remove(reader)
        save(
            directory / "case-status.json",
            {
                "passed": True,
                "kind": kind,
                "object_ceiling": objects,
                "actual_attempted": done["attempted"],
                "acknowledged": done["acknowledged"],
                "ambiguous": done["ambiguous"],
            },
        )
        if kind == "healthy" and not (RESULTS / "control-case").exists():
            (RESULTS / "control-case").write_text(run)
        print(run)
    except BaseException as error:
        save(
            directory / "case-status.json",
            {"passed": False, "kind": kind, "error": str(error)},
        )
        raise
    finally:
        if stopped:
            compose("start", stopped, check=False)
        (directory / "release-writer").touch()
        (directory / "stop-writer").touch()
        (directory / "stop-reader").touch()
        for cid in actors:
            logs = command(["docker", "logs", cid], capture=True, check=False)
            (directory / f"failed-{cid[:12]}.log").write_text(logs.stdout + logs.stderr)
            command(["docker", "stop", "--time", "3", cid], capture=True, check=False)
        if sampler:
            sampler.terminate()
            sampler.wait(timeout=10)
