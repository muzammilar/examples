"""Own one Pinot lab; preserve source acknowledgements through server recovery."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
RESULTS = ROOT / "results"
PROJECT = "pinot-delivery-status"
os.chdir(ROOT)
os.environ["LAB_UID"] = str(os.getuid())
os.environ["COMPOSE_PROJECT_NAME"] = PROJECT


def command(args, *, capture=False, check=True):
    result = subprocess.run(args, text=True, capture_output=capture, check=False)
    if check and result.returncode:
        if capture:
            sys.stderr.write(result.stdout or "")
            sys.stderr.write(result.stderr or "")
        result.check_returncode()
    return result


endpoint = os.environ.get("DOCKER_HOST")
if endpoint is None:
    endpoint = subprocess.check_output(
        ["docker", "context", "inspect", "--format", '{{(index .Endpoints "docker").Host}}'],
        text=True,
        timeout=15,
    )
endpoint = endpoint.strip()
if not endpoint.startswith("unix:///") or any(c in endpoint for c in "\n\r\0"):
    raise SystemExit("Local absolute Unix Docker endpoint required")
os.environ.pop("DOCKER_CONTEXT", None)
os.environ["DOCKER_HOST"] = endpoint
DC = [
    "docker",
    "compose",
    "--project-name",
    PROJECT,
    "--project-directory",
    str(ROOT),
    "--file",
    str(ROOT / "compose.yaml"),
]
ROLES = ["zookeeper", "kafka", "controller", "broker", "server1", "server2", "server3"]


def compose(*args, **kwargs):
    return command([*DC, *args], **kwargs)


def workload(*args):
    return compose(
        "run", "--rm", "--no-deps", "verifier", *args, capture=True
    ).stdout.strip()


def save(path, value):
    with path.open("x") as file:
        json.dump(value, file, indent=2)
        file.write("\n")
        file.flush()
        os.fsync(file.fileno())


def inspect(cid):
    return json.loads(command(["docker", "inspect", cid], capture=True).stdout)[0]


def owner():
    receipts = json.loads((RESULTS / "ownership.json").read_text())
    for role, cid in receipts.items():
        actual = compose("ps", "--all", "--quiet", role, capture=True).stdout.strip()
        labels = inspect(cid)["Config"]["Labels"]
        if actual != cid or labels.get("com.docker.compose.project.working_dir") != str(
            ROOT
        ):
            raise RuntimeError(f"Ownership mismatch for {role}")
    return receipts


def no_actors():
    for role in ("producer", "live-reader", "verifier"):
        live = command(
            [
                "docker",
                "ps",
                "--filter",
                f"label=com.docker.compose.project={PROJECT}",
                "--filter",
                f"label=com.docker.compose.service={role}",
                "--quiet",
            ],
            capture=True,
        ).stdout.strip()
        if live:
            raise RuntimeError(f"Live {role} prevents another lifecycle operation")


def wait_file(path, actor=None, seconds=150):
    deadline = time.monotonic() + seconds
    while not path.exists():
        if actor and not inspect(actor)["State"]["Running"]:
            raise RuntimeError(f"Actor exited before {path.name}: {actor}")
        if time.monotonic() > deadline:
            raise TimeoutError(f"Waiting for {path}")
        time.sleep(0.2)


def actor_start(run, role, mode):
    return compose(
        "run",
        "--detach",
        "--no-deps",
        "--name",
        f"{PROJECT}-{run}-{role}",
        role,
        mode,
        run,
        capture=True,
    ).stdout.strip()


def actor_finish(directory, cid, role):
    deadline = time.monotonic() + 180
    while inspect(cid)["State"]["Running"]:
        if time.monotonic() > deadline:
            raise TimeoutError(
                f"Actor {role} exceeded deadline; outcome remains ambiguous"
            )
        time.sleep(0.2)
    state = inspect(cid)["State"]
    logs = command(["docker", "logs", cid], capture=True)
    (directory / f"{role}.log").write_text(logs.stdout + logs.stderr)
    save(directory / f"{role}-exit.json", state)
    if state["ExitCode"] != 0 or state["OOMKilled"]:
        raise RuntimeError(f"Actor {role} failed; container retained")
    command(["docker", "rm", cid], capture=True)


def all_cases():
    return sorted(
        p for p in (RESULTS / "cases").glob("*") if (p / "producer.jsonl").exists()
    )


def verify_all():
    paths = all_cases()
    if not paths:
        raise RuntimeError("No source corpus to verify")
    digest = hashlib.sha256()
    for directory in paths:
        status = json.loads((directory / "case-status.json").read_text())
        if not status["passed"]:
            raise RuntimeError("Original failed source case blocks teardown")
        workload("verify", directory.name)
        for name in ("fixture.json", "producer.jsonl", "case-status.json"):
            with (directory / name).open("rb") as stream:
                hashlib.file_digest(stream, lambda: digest)
    return digest.hexdigest()


def redundancy(run):
    directory = RESULTS / "cases" / run
    deadline = time.monotonic() + 120
    expected = {f"Server_server{i}_8098" for i in (1, 2, 3)}
    while True:
        workload("topology", run)
        latest = sorted(directory.glob("externalview-*.json"))[-1]
        segments = json.loads(latest.read_text()).get("REALTIME") or {}
        if segments and all(
            set(replicas) == expected
            and all(state in ("ONLINE", "CONSUMING") for state in replicas.values())
            for replicas in segments.values()
        ):
            return {
                "segments": len(segments),
                "copies_per_segment": 3,
                "native_externalview": latest.name,
            }
        if time.monotonic() > deadline:
            raise TimeoutError("Native three-copy assignment did not recover")
        time.sleep(2)


def scenario(kind, rows):
    owner()
    no_actors()
    available = (
        int(
            compose("exec", "-T", "server1", "df", "-Pk", "/var/pinot", capture=True)
            .stdout.splitlines()[1]
            .split()[3]
        )
        * 1024
    )
    if available < 4 * 1024**3 + rows * 8192:
        raise RuntimeError("Insufficient Docker disk reserve; no source input started")
    run = workload("init", str(rows))
    directory = RESULTS / "cases" / run
    fixture = json.loads((directory / "fixture.json").read_text())
    actors = []
    stopped = False
    sampler = None
    try:
        compose(
            "exec",
            "-T",
            "kafka",
            "/opt/kafka/bin/kafka-topics.sh",
            "--bootstrap-server",
            "kafka:9092",
            "--create",
            "--topic",
            fixture["topic"],
            "--partitions",
            "3",
            "--replication-factor",
            "1",
        )
        workload("setup", run)
        disk = (directory / "disk-samples.tsv").open("x")
        sampler = subprocess.Popen(["bash", "scripts/sample-disk.sh"], stdout=disk)
        disk.close()
        (RESULTS / "phase").write_text(f"{kind}:publish")
        producer = actor_start(run, "producer", "produce")
        actors.append(producer)
        wait_file(directory / "producer-ready.json", producer)
        reader = actor_start(run, "live-reader", "watch")
        actors.append(reader)
        wait_file(directory / "reader-ready.json", reader)
        save(directory / "initial-redundancy.json", redundancy(run))
        if kind == "server-loss":
            (RESULTS / "phase").write_text("server-loss:outage")
            cid = owner()["server1"]
            command(["docker", "kill", cid], capture=True)
            stopped = True
            fault_started = time.monotonic()
            save(directory / "fault-state.json", inspect(cid)["State"])
        (directory / "release-producer").touch()
        actor_finish(directory, producer, "producer")
        actors.remove(producer)
        if stopped:
            # Verify the final acknowledged state while the server is still down.
            workload("verify", run)
            save(
                directory / "verified-during-outage.json",
                {"passed": True, "at_ns": time.time_ns()},
            )
            # Hold beyond the native ZooKeeper session deadline, rather than
            # disguising a quick process restart as cluster failover.
            while time.monotonic() - fault_started < 45:
                time.sleep(0.5)
            compose("start", "server1")
            stopped = False
            save(
                directory / "restarted-server-state.json",
                inspect(owner()["server1"])["State"],
            )
        save(directory / "final-redundancy.json", redundancy(run))
        workload("verify", run)
        (directory / "stop-reader").touch()
        actor_finish(directory, reader, "live-reader")
        actors.remove(reader)
        save(
            directory / "case-status.json", {"passed": True, "kind": kind, "rows": rows}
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
            compose("start", "server1", check=False)
        (directory / "release-producer").touch()
        (directory / "stop-reader").touch()
        for cid in actors:
            command(["docker", "stop", "--time", "3", cid], capture=True, check=False)
        if sampler:
            sampler.terminate()
            sampler.wait(timeout=10)


def main():
    action = sys.argv[1]
    if action == "check":
        compose("--profile", "tools", "config", "--quiet")
        compose("build", "verifier")
        source = command(
            [
                "docker",
                "run",
                "--rm",
                "--network",
                "none",
                "pinot-delivery-workload:local",
                "source",
            ],
            capture=True,
        ).stdout
        lines = [
            f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n"
            for p in sorted((ROOT / "delivery-workload").glob("*.go"))
        ]
        for name in ("go.mod", "go.sum"):
            lines.append(
                f"{hashlib.sha256((ROOT / 'delivery-workload' / name).read_bytes()).hexdigest()}  {name}\n"
            )
        if source != "".join(lines):
            raise RuntimeError("Image source hashes differ from the checkout")
        (ROOT / ".build").mkdir(exist_ok=True)
        (ROOT / ".build/image-source.sha256").write_text(source)
    elif action == "docker-up":
        anonymous = ROOT / ".build/anonymous-docker"
        anonymous.mkdir(parents=True, exist_ok=True)
        (anonymous / "config.json").write_text("{}\n")
        config = json.loads(
            compose(
                "--profile", "tools", "config", "--format", "json", capture=True
            ).stdout
        )
        images = {config["services"][role]["image"] for role in ROLES}
        for image in sorted(images):
            command(["docker", "--config", str(anonymous), "pull", image])
        if (RESULTS / "ownership.json").exists():
            owner()
        else:
            for resource in ("container", "volume", "network"):
                existing = command(
                    (
                        [
                            "docker",
                            resource,
                            "ls",
                            "--all",
                            "--filter",
                            f"label=com.docker.compose.project={PROJECT}",
                            "--quiet",
                        ]
                        if resource == "container"
                        else [
                            "docker",
                            resource,
                            "ls",
                            "--filter",
                            f"label=com.docker.compose.project={PROJECT}",
                            "--quiet",
                        ]
                    ),
                    capture=True,
                ).stdout.strip()
                if existing:
                    raise RuntimeError(
                        "Unreceipted owned resources; inspect before adoption"
                    )
            compose("create", *ROLES)
            save(
                RESULTS / "ownership.json",
                {
                    role: compose(
                        "ps", "--all", "--quiet", role, capture=True
                    ).stdout.strip()
                    for role in ROLES
                },
            )
        compose("up", "--detach", "--wait", "--wait-timeout", "150", *ROLES)
        deadline = time.monotonic() + 150
        while True:
            try:
                workload("health")
                break
            except subprocess.CalledProcessError:
                if time.monotonic() > deadline:
                    raise
                time.sleep(2)
    elif action == "up":
        owner()
        no_actors()
        if (RESULTS / "control-case").exists():
            print(verify_all())
        else:
            scenario("healthy", int(os.environ.get("CONTROL_ROWS", "10000")))
    elif action == "test":
        owner()
        no_actors()
        print(verify_all())
    elif action == "failover":
        owner()
        no_actors()
        verify_all()
        scenario("server-loss", int(os.environ.get("ROWS", "100000")))
    elif action == "benchmark":
        owner()
        no_actors()
        verify_all()
        latest = all_cases()[-1]
        (RESULTS / "phase").write_text("benchmark:customer-filters")
        workload("benchmark", latest.name)
    elif action == "down":
        owner()
        no_actors()
        (RESULTS / "verified-teardown").write_text(verify_all())
        compose("rm", "--force", "producer", "live-reader", "verifier")
    elif action == "docker-down":
        receipts = owner()
        volumes = {
            mount["Name"]
            for cid in receipts.values()
            for mount in inspect(cid)["Mounts"]
            if mount["Type"] == "volume"
        }
        no_actors()
        if verify_all() != (RESULTS / "verified-teardown").read_text():
            raise RuntimeError("Witnesses changed after verification")
        compose("--profile", "tools", "down", "--volumes", "--remove-orphans")
        remaining = set(
            command(
                ["docker", "volume", "ls", "--format", "{{.Name}}"], capture=True
            ).stdout.splitlines()
        )
        if volumes & remaining:
            raise RuntimeError("Owned volumes remain after teardown")
        for resource in ("container", "network"):
            args = [
                "docker",
                resource,
                "ls",
                "--filter",
                f"label=com.docker.compose.project={PROJECT}",
                "--quiet",
            ]
            if resource == "container":
                args.append("--all")
            if command(args, capture=True).stdout.strip():
                raise RuntimeError("Owned resources remain after teardown")
        command(["docker", "image", "rm", "pinot-delivery-workload:local"])
        retired = RESULTS / "retired" / str(time.time_ns())
        retired.mkdir(parents=True)
        for name in ("cases", "ownership.json", "control-case", "verified-teardown"):
            (RESULTS / name).rename(retired / name)
    elif action == "status":
        owner()
        compose("ps", "--all")
    elif action == "preserve-stop":
        owner()
        no_actors()
        compose("stop", *ROLES)
    else:
        raise RuntimeError("Unknown lifecycle action")


if __name__ == "__main__":
    RESULTS.mkdir(exist_ok=True)
    lock = RESULTS / "controller-lock"
    lock.mkdir()
    try:
        main()
    finally:
        lock.rmdir()
