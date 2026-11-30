"""Separate cross-mount ownership and filer-outage cases with retained witnesses."""

from contextlib import ExitStack
import json
import subprocess
import sys
import time
import uuid

import control as c
from report import fault_admission, reporter_identity


def wait_for(predicate, timeout=45):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if predicate():
            return
        time.sleep(0.1)
    raise TimeoutError("No expected workload progress before deadline")


def inspect(role):
    identifier = c.command("ps", "--all", "--quiet", role).strip()
    if not identifier or "\n" in identifier:
        raise RuntimeError("Expected one owned container")
    containers = json.loads(
        subprocess.check_output(["docker", "inspect", identifier], text=True)
    )
    return fault_admission("inspect", role=role, containers=containers)


def progress(journal, reader, run, seed, protocol, actors):
    if any(process.poll() is not None for process in actors):
        raise RuntimeError("Workload actor exited during filer recovery")
    value = fault_admission(
        "progress",
        journal=str(journal),
        reader=str(reader),
        run=run,
        seed=seed,
        protocol=protocol,
    )
    if any(process.poll() is not None for process in actors):
        raise RuntimeError("Workload actor exited while capturing progress")
    return value["acks"], value["cycles"]


def actor(service, executable, args, path):
    with path.open("x") as stream:
        return subprocess.Popen(
            [*c.COMPOSE, "exec", "-T", service, "timeout", "180", executable, *args],
            cwd=c.ROOT,
            text=True,
            stdout=stream,
            stderr=subprocess.STDOUT,
        )


def stop_actor(service, process, marker):
    marker.touch()
    try:
        process.wait(timeout=35)
    except subprocess.TimeoutExpired:
        # Stop only our workload container; keep the external witness.
        c.command("stop", service)
        process.wait(timeout=10)


def locks(directory):
    run = uuid.uuid4().hex
    c.save(
        directory / "probe.json",
        {"run": run, "open_mode": "read-only", "lock": "LOCK_EX|LOCK_NB"},
    )
    process = actor(
        "files-writer", "files-workload", ["lock-hold", run], directory / "holder.log"
    )
    try:
        wait_for(
            lambda: process.poll() is None
            and fault_admission("lock-held", path=str(directory / "holder.log")),
            timeout=15,
        )
        contender = actor(
            "files-reader",
            "files-workload",
            ["lock-try", run],
            directory / "contender.log",
        )
        try:
            code = contender.wait(timeout=25)
        finally:
            if contender.poll() is None:
                contender.terminate()
                contender.wait(timeout=5)
        if code:
            raise RuntimeError("Lock contender failed; original output preserved")
        fault_admission("lock-denied", path=str(directory / "contender.log"))
        if process.poll() is not None:
            raise RuntimeError("No bounded denial while holder was still running")
        identity = {}
        for role in ("writer", "reader"):
            raw = c.command(
                "exec",
                "-T",
                "files-" + role,
                "stat",
                "--printf=%d %i %s\n",
                "/mnt/lab/" + run + ".lock",
            )
            device, inode, size = map(int, raw.split())
            identity[role] = {"device": device, "inode": inode, "size": size}
        left, right = identity["writer"], identity["reader"]
        if left["device"] == right["device"] or (left["inode"], left["size"]) != (
            right["inode"],
            right["size"],
        ):
            raise RuntimeError("Lock probes did not see one file on distinct mounts")
        if process.wait(timeout=25):
            raise RuntimeError("Lock holder failed")
    finally:
        if process.poll() is None:
            process.terminate()
            process.wait(timeout=5)
    return {
        "cross_mount_flock": "denied while independent mount held exclusive lock",
        "dlm": True,
        "run": run,
        "mount_file_identity": identity,
    }


def outage(directory):
    stop_root = c.ROOT / "results"
    fixture_path = stop_root / "fixture.json"
    fixture = json.loads(fixture_path.read_text())
    if fixture["stage"] != "ready":
        raise RuntimeError("Initial correctness gate has not passed")
    c.audit(directory)
    run = uuid.uuid4().hex
    before = {
        role: inspect(role) for role in [*c.STORAGE, "files-writer", "files-reader"]
    }
    c.save(directory / "before.json", before)
    fault_admission("baseline", before=before)
    fixture["runs"].append(run)
    c.save(fixture_path, fixture)
    with ExitStack() as cleanup:
        writer = actor(
            "files-writer",
            "files-workload",
            ["writer", run, "512", str(fixture["payload_bytes"])],
            directory / "writer.log",
        )
        cleanup.callback(
            stop_actor, "files-writer", writer, stop_root / ("stop-writer-" + run)
        )
        reader = actor(
            "files-reader",
            "files-workload",
            ["reader", fixture["runs"][0], run],
            directory / "reader.log",
        )
        cleanup.callback(
            stop_actor, "files-reader", reader, stop_root / ("stop-reader-" + run)
        )
        return recover_filers(
            directory, run, fixture["runs"][0], before, writer, reader
        )


def recover_filers(directory, run, seed, before, writer, reader):
    injected = restored = False
    try:
        witness = c.ROOT / "results/journals" / (run + ".jsonl")

        def reaches(required_acks, required_cycles):
            acks, cycles = progress(
                witness,
                directory / "reader.log",
                run,
                seed,
                "fuse",
                (writer, reader),
            )
            return acks >= required_acks and cycles >= required_cycles

        wait_for(lambda: reaches(5, 1))
        start = time.monotonic()
        injected = True
        c.command("kill", "--signal", "SIGKILL", "filer0", "filer1")
        killed = {role: inspect(role) for role in ("filer0", "filer1")}
        c.save(directory / "killed.json", killed)
        fault_admission("killed", before=before, observed=killed)
        time.sleep(10)
        c.command("up", "-d", "--wait", "filer0", "filer1")
        restored = True
        at_restore, read_at_restore = progress(
            witness,
            directory / "reader.log",
            run,
            seed,
            "fuse",
            (writer, reader),
        )
        wait_for(lambda: reaches(at_restore + 5, read_at_restore + 3))
        (c.ROOT / "results" / ("stop-writer-" + run)).touch()
        if writer.wait(timeout=30):
            raise RuntimeError(
                "Live writer failed; ambiguous outcomes remain unqualified"
            )
        verified = c.audit(directory)
        (c.ROOT / "results" / ("stop-reader-" + run)).touch()
        if reader.wait(timeout=30):
            raise RuntimeError("Live historical reader failed")
        after = {role: inspect(role) for role in before}
        c.save(directory / "after.json", after)
        fault_admission("recovered", before=before, observed=after)
        return verified | {
            "fault": "both filer processes SIGKILL",
            "held_s": 10,
            "fault_through_final_verification_s": time.monotonic() - start,
            "input_reloaded": False,
        }
    finally:
        if injected and not restored:
            c.command("up", "-d", "--wait", "filer0", "filer1")


def main():
    mode = sys.argv[1]
    if mode not in ("locks", "filer-failure"):
        raise ValueError(mode)
    reporter_identity()
    directory = c.ROOT / "results" / (mode + "-" + str(time.time_ns()))
    directory.mkdir(parents=True)
    c.save(directory / "status.json", {"passed": False, "mode": mode})
    result = locks(directory) if mode == "locks" else outage(directory)
    c.save(directory / "result.json", result)
    c.save(directory / "status.json", {"passed": True, "mode": mode})
    print(json.dumps({"passed": True, "evidence": str(directory)}))


if __name__ == "__main__":
    main()
