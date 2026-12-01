"""Independent body/replica checks and a live native-fencing failover case."""

import datetime
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import time
import uuid

import lab
from replica_evidence import ReplicaEvidence


def save(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")


def events(text):
    return [json.loads(line) for line in text.splitlines() if line.startswith("{")]


def cpp(mode, run, directory):
    result = lab.command(
        "run",
        "--rm",
        "--no-deps",
        "-e",
        "RUN_ID=" + run,
        "files-writer",
        mode,
        check=False,
        timeout=180,
    )
    target = directory / (mode + "-" + str(time.time_ns()) + ".log")
    target.write_text(result.stdout + result.stderr)
    records = events(result.stdout)
    expected = hashlib.sha256(
        (lab.ROOT / "files-workload/main.cpp").read_bytes()
    ).hexdigest()
    if result.returncode or not any(
        r.get("source_sha256") == expected for r in records
    ):
        raise RuntimeError(
            "Native client failed/source mismatch; preserve " + str(target)
        )
    return records


def read_witness(run):
    return lab.execute("tools", "cat", "/witness/" + run + "/journal.jsonl").stdout


def witness(run):
    raw = read_witness(run)
    return raw, [json.loads(line) for line in raw.splitlines() if line.endswith("}")]


def control(run, name, value):
    if not re.fullmatch("[0-9a-f]{32}", run) or name not in (
        "phase",
        "stop",
        "stop-reader",
    ):
        raise ValueError("Unexpected witness control path")
    code = (
        'from pathlib import Path; import os,sys; p=Path("/witness")/sys.argv[1]/sys.argv[2]; '
        't=p.with_name(p.name+".tmp"); f=t.open("w"); f.write(sys.argv[3]); f.flush(); os.fsync(f.fileno()); f.close(); os.replace(t,p)'
    )
    lab.execute("witness-control", "python3", "-c", code, run, name, value)


def fixture():
    return json.loads((lab.ROOT / "results/fixture.json").read_text())


def namespace_keys(raw):
    return dict(
        line.split("=", 1)
        for line in raw.splitlines()
        if "=" in line and not line.startswith("#")
    )


def audit(directory, evidence):
    fixture_state = fixture()
    cases = [
        read
        for p in (lab.ROOT / "results/cases").glob("*/case.json")
        if (read := json.loads(p.read_text()))["fixture"] == fixture_state["id"]
    ]
    witnesses = {}
    for case in cases:
        run = case["run_id"]
        if not re.fullmatch("[0-9a-f]{32}", run) or run in witnesses:
            raise ValueError("Invalid or duplicate HDFS case run")
        records = cpp("verify", run, directory)
        proofs = [row for row in records if row.get("event") == "verified"]
        if (
            len(proofs) != 1
            or proofs[0].get("acknowledged_missing") != 0
            or proofs[0].get("wrong") != 0
        ):
            raise ValueError("No complete ACK verification result")
        raw = read_witness(run)
        (directory / (run + "-journal.jsonl")).write_text(raw)
        witnesses[run] = {"acks": proofs[0]["acks"], "journal": raw}
    native = lab.execute(
        "tools", "hdfs", "fsck", "/lab/objects", "-files", "-blocks", "-locations"
    )
    (directory / "fsck.txt").write_text(native.stdout + native.stderr)
    pool = namespace_keys(fixture_state["namespace"])["blockpoolID"]
    capture = {"fsck": native.stdout, "witnesses": witnesses, "blockpool": pool}
    plan = evidence.check("plan", **capture)
    (directory / "physical-reader.sha256").write_text(evidence.reader_sha256 + "\n")
    arguments = json.dumps(plan["files"])
    copies = {}
    for node in ("dn1", "dn2", "dn3"):
        result = lab.execute(
            node, "python3", "-c", evidence.reader_source, arguments, pool, check=False
        )
        (directory / (node + "-bodies.json")).write_text(result.stdout)
        if result.returncode:
            (directory / (node + "-readback.log")).write_text(result.stderr)
            raise RuntimeError("Physical readback failed on " + node)
        copies[node] = json.loads(result.stdout)
    report = evidence.check("verify", copies=copies, **capture)
    save(directory / "replicas.json", report)


def baseline(directory, evidence):
    index = lab.ROOT / "results/fixture.json"
    if index.exists():
        raise RuntimeError("Fixture exists; verify/recover it instead of reseeding")
    data = {
        "id": uuid.uuid4().hex,
        "namespace": lab.execute("nn1", "cat", "/data/name/current/VERSION").stdout,
    }
    save(index, data)
    run = uuid.uuid4().hex
    case = lab.ROOT / "results/cases" / run
    case.mkdir(parents=True)
    save(case / "case.json", {"fixture": data["id"], "run_id": run, "mode": "seed"})
    cpp("seed", run, directory)
    audit(directory, evidence)
    save(
        directory / "result.json",
        {"baseline": "passed", "seed_bytes": 67108864, "run_id": run},
    )


def logs(identifier):
    return subprocess.check_output(
        ["docker", "logs", identifier], text=True, stderr=subprocess.STDOUT
    )


def target_exec(identifier, *arguments, check=True):
    result = subprocess.run(
        ["docker", "exec", "--user", "hadoop", identifier, *arguments],
        cwd=lab.ROOT,
        text=True,
        capture_output=True,
        timeout=120,
    )
    if check and result.returncode:
        raise RuntimeError(f"NameNode command failed: {result.stderr}")
    return result


def process_start(stat):
    fields = stat.rpartition(")")[2].split()
    if len(fields) <= 19 or not fields[19].isascii() or not fields[19].isdecimal():
        raise ValueError("Missing NameNode process start time")
    return fields[19]


def retire_actor(directory, mode, identifier):
    info = json.loads(
        subprocess.check_output(["docker", "inspect", identifier], text=True)
    )[0]
    labels = info["Config"]["Labels"]
    if (
        labels.get("com.docker.compose.project") != "hadoop-metadata-ha"
        or labels.get("com.docker.compose.project.working_dir") != str(lab.ROOT)
        or labels.get("com.docker.compose.service") != "files-" + mode
    ):
        raise ValueError("Unexpected actor ownership")
    if info["State"]["Running"]:
        subprocess.run(["docker", "stop", "--time", "20", identifier], check=True)
    (directory / (mode + ".log")).write_text(logs(identifier))
    save(
        directory / (mode + "-container.json"),
        json.loads(
            subprocess.check_output(["docker", "inspect", identifier], text=True)
        )[0],
    )
    subprocess.run(["docker", "rm", identifier], check=True)


def undo_pause(target, pid, proc, start_ticks, standby):
    current = target_exec(target, "cat", proc + "/stat", check=False)
    if current.returncode != 0 or process_start(current.stdout) != start_ticks:
        return
    if lab.states()[standby].get("State") != "standby":
        raise RuntimeError(
            "Preserved the paused NameNode without proof the peer is standby"
        )
    target_exec(target, "kill", "-CONT", pid)


def failover(directory, evidence):
    initial = directory / "before"
    initial.mkdir()
    audit(initial, evidence)
    before = lab.wait_roles()
    old = next(n for n, v in before.items() if v["State"] == "active")
    new = "nn2" if old == "nn1" else "nn1"
    run = uuid.uuid4().hex
    case = lab.ROOT / "results/cases" / run
    case.mkdir(parents=True)
    save(
        case / "case.json",
        {"fixture": fixture()["id"], "run_id": run, "mode": "pause-fence"},
    )
    actors = {}
    recovered = False
    pause_attempted = False
    try:
        for service, mode in (("files-writer", "writer"), ("files-reader", "reader")):
            name = "hdfs-ha-" + mode + "-" + run[:12]
            identifier = lab.command(
                "run",
                "--no-deps",
                "-d",
                "--name",
                name,
                "-e",
                "RUN_ID=" + run,
                "-e",
                "DURATION_S=120",
                service,
                mode,
            ).stdout.strip()
            actors[mode] = identifier
        deadline = time.monotonic() + 40
        while time.monotonic() < deadline:
            try:
                _, history = witness(run)
            except RuntimeError:
                history = []
            reads = events(logs(actors["reader"]))
            if (
                sum(r["event"] == "ack" for r in history) >= 5
                and sum(r.get("result") == "ok" for r in reads) >= 3
            ):
                break
            time.sleep(0.5)
        else:
            raise TimeoutError("Live writer/reader did not establish progress")
        control(run, "phase", "fault")
        identity = json.loads(
            subprocess.check_output(
                ["docker", "inspect", lab.command("ps", "-q", old).stdout.strip()],
                text=True,
            )
        )[0]
        target = identity["Id"]
        labels = identity["Config"]["Labels"]
        if (
            labels.get("com.docker.compose.project") != "hadoop-metadata-ha"
            or labels.get("com.docker.compose.project.working_dir") != str(lab.ROOT)
            or labels.get("com.docker.compose.service") != old
            or not re.fullmatch("[0-9a-f]{64}", target)
        ):
            raise ValueError("Wrong fault ownership")
        pid = target_exec(
            target, "cat", "/control/hadoop-hadoop-namenode.pid"
        ).stdout.strip()
        if not pid.isascii() or not pid.isdecimal() or int(pid) <= 1:
            raise ValueError("Unexpected native daemon PID")
        proc = "/proc/" + pid
        cmdline = target_exec(target, "cat", proc + "/cmdline").stdout
        start_ticks = process_start(target_exec(target, "cat", proc + "/stat").stdout)
        selected = {
            "roles": before,
            "node": old,
            "pid": pid,
            "container_id": target,
            "cmdline": cmdline,
            "start_ticks": start_ticks,
            "project": labels.get("com.docker.compose.project"),
            "service": labels.get("com.docker.compose.service"),
            "checkout": str(lab.ROOT),
            "working_dir": labels.get("com.docker.compose.project.working_dir"),
        }
        save(directory / "before-injection.json", selected)
        evidence.check("fence-preflight", **selected)
        fence_since = (
            datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(seconds=1)
        ).isoformat()
        started = time.monotonic()
        pause_attempted = True
        target_exec(target, "kill", "-STOP", pid)
        state = target_exec(target, "cat", proc + "/status").stdout
        (directory / "paused-process.txt").write_text(state)
        evidence.check("fence-paused", pid=pid, status=state)
        deadline = time.monotonic() + 60
        with (directory / "roles.jsonl").open("x") as observations:
            while time.monotonic() < deadline:
                roles = lab.states()
                observations.write(
                    json.dumps(
                        {"elapsed_s": time.monotonic() - started, "roles": roles}
                    )
                    + "\n"
                )
                observations.flush()
                if (
                    roles[new].get("State") == "active"
                    and roles[old].get("State") != "active"
                ):
                    break
                time.sleep(0.5)
            else:
                raise TimeoutError(
                    "Standby did not become active within the declared 60s bound"
                )
        fence_logs = lab.command(
            "logs",
            "--since",
            fence_since,
            "--no-color",
            "--no-log-prefix",
            "zkfc" + new[-1],
        ).stdout
        (directory / "fencing.log").write_text(fence_logs)
        old_pid = target_exec(target, "test", "-e", proc, check=False)
        absence = {
            "exit": old_pid.returncode,
            "stdout": old_pid.stdout,
            "stderr": old_pid.stderr,
        }
        save(directory / "fenced-process-absence.json", absence)
        evidence.check(
            "fence-complete",
            node=old,
            pid=pid,
            roles=roles,
            logs=fence_logs,
            absence=absence,
        )
        failover_seconds = time.monotonic() - started
        _, history = witness(run)
        acks_before = sum(r["event"] == "ack" for r in history)
        control(run, "phase", "recovery")
        target_exec(
            target,
            "hdfs",
            "--config",
            "/tmp/hadoop-role-conf",
            "--daemon",
            "start",
            "namenode",
        )
        roles = lab.wait_roles(expected_active=new)
        recovered = True
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            _, history = witness(run)
            if sum(r["event"] == "ack" for r in history) >= acks_before + 5:
                break
            time.sleep(0.5)
        else:
            raise TimeoutError("Writes did not resume after failover/rejoin")
        control(run, "stop", "stop")
        writer_status = subprocess.check_output(
            ["docker", "wait", actors["writer"]], text=True, timeout=30
        ).strip()
        control(run, "stop-reader", "stop")
        reader_status = subprocess.check_output(
            ["docker", "wait", actors["reader"]], text=True, timeout=30
        ).strip()
        if writer_status != "0" or reader_status != "0":
            raise ValueError("A live workload actor failed")
        audit(directory, evidence)
        _, history = witness(run)
        save(
            directory / "result.json",
            {
                "failover": "passed",
                "old_active": old,
                "new_active": new,
                "observed_failover_and_fencing_s": failover_seconds,
                "input_reloaded": False,
                "roles_after_rejoin": roles,
                "acks_after": sum(r["event"] == "ack" for r in history),
            },
        )
    finally:
        primary = sys.exc_info()[1]
        cleanup_errors = []
        try:
            for mode, identifier in actors.items():
                try:
                    retire_actor(directory, mode, identifier)
                except Exception as error:
                    cleanup_errors.append(error)
        finally:
            if pause_attempted and not recovered:
                try:
                    undo_pause(target, pid, proc, start_ticks, new)
                except Exception as error:
                    cleanup_errors.append(error)
        for error in cleanup_errors:
            print(f"Failover cleanup failed: {error}", file=sys.stderr)
        if cleanup_errors and primary is None:
            raise RuntimeError("Failed to clean up the failover case") from cleanup_errors[0]


def main():
    mode = sys.argv[1]
    if mode not in ("baseline", "verify", "failover"):
        raise ValueError(mode)
    evidence = ReplicaEvidence()
    directory = lab.ROOT / "results" / (mode + "-" + str(time.time_ns()))
    directory.mkdir(parents=True)
    lab.wait_roles()
    if mode != "baseline":
        before = namespace_keys(fixture()["namespace"])
        now = namespace_keys(
            lab.execute("nn1", "cat", "/data/name/current/VERSION").stdout
        )
        if any(
            before[k] != now[k] for k in ("clusterID", "namespaceID", "blockpoolID")
        ):
            raise ValueError("Witness belongs to a different namespace; never reseed")
    if mode == "baseline":
        baseline(directory, evidence)
    elif mode == "verify":
        audit(directory, evidence)
    else:
        failover(directory, evidence)
    print(json.dumps({"mode": mode, "passed": True, "evidence": str(directory)}))


if __name__ == "__main__":
    main()
