"""Owned fixture setup, retained-state validation, and evidence-preserving teardown."""

import fcntl
import hashlib
import json
import os
import subprocess
import sys
import time
import urllib.request
import uuid

import enrichment_control as control
import enrichment_lab as lab
import enrichment_probes as probes
import prepare_workload
import retained_history

PORTS = dict(
    CONNECT_PORT=8083,
    PROCESSOR_PORT=8080,
    POSTGRES_PORT=55432,
    KAFKA_BROKER_1_PORT=29092,
    KAFKA_BROKER_2_PORT=39092,
    KAFKA_BROKER_3_PORT=49092,
)


def inventory():
    # A successful complete listing, rather than a failed inspect, proves absence.
    ids = lab.call(["docker", "ps", "--all", "--quiet", "--no-trunc"]).splitlines()
    containers = json.loads(lab.call(["docker", "inspect", *ids])) if ids else []
    names = lab.call(["docker", "volume", "ls", "--quiet"]).splitlines()
    volumes = (
        json.loads(lab.call(["docker", "volume", "inspect", *names])) if names else []
    )
    ids = lab.call(["docker", "network", "ls", "--quiet"]).splitlines()
    networks = (
        json.loads(lab.call(["docker", "network", "inspect", *ids])) if ids else []
    )
    return {"containers": containers, "volumes": volumes, "networks": networks}


def evidence_digest(value):
    return hashlib.sha256(
        json.dumps(
            value, sort_keys=True, separators=(",", ":"), allow_nan=False
        ).encode()
    ).hexdigest()


def custody_rows(rows):
    # Only policy fields cross the native boundary. Opaque hashes retain exact
    # foreign metadata comparisons without forwarding environment/health values.
    result = []
    for row in rows:
        item = {key: row[key] for key in ("Id", "Image") if key in row}
        labels = row.get("Config", {}).get("Labels") or {}
        item["Config"] = {
            "Labels": {
                key: labels[key]
                for key in (
                    "com.docker.compose.project",
                    "com.docker.compose.project.working_dir",
                    "com.docker.compose.service",
                )
                if key in labels
            }
        }
        if "Mounts" in row:
            item["Mounts"] = [
                {key: mount[key] for key in ("Type", "Name") if key in mount}
                for mount in row["Mounts"]
            ]
        if "State" in row:
            item["State"] = {"Running": row["State"].get("Running")}
            item["state_sha256"] = evidence_digest(row["State"])
        result.append(item)
    return result


def custody_snapshot(snapshot):
    return {
        "containers": custody_rows(snapshot["containers"]),
        "volumes": [
            {
                "Name": row["Name"],
                "Labels": {
                    "com.docker.compose.project": (row.get("Labels") or {}).get(
                        "com.docker.compose.project"
                    )
                },
                "metadata_sha256": evidence_digest(row),
            }
            for row in snapshot.get("volumes", [])
        ],
        "networks": [
            {
                "Labels": {
                    "com.docker.compose.project": (row.get("Labels") or {}).get(
                        "com.docker.compose.project"
                    )
                }
            }
            for row in snapshot.get("networks", [])
        ],
    }


def owned(snapshot):
    indices = retained_history.custody("owned", snapshot=custody_snapshot(snapshot))
    return [snapshot["containers"][index] for index in indices]


def mounted_volumes(rows):
    return set(retained_history.custody("mounted", rows=custody_rows(rows)))


def assert_absent(snapshot, names=()):
    retained_history.custody(
        "absent",
        snapshot=custody_snapshot(snapshot),
        names=list(names),
    )


def archive_closed(snapshot):
    receipt = lab.owner()
    old = lab.STATE / "resources.json"
    names = json.loads(old.read_text())["volumes"] if old.exists() else []
    assert_absent(snapshot, names)
    destination = lab.STATE / "archives" / receipt["owner"]
    destination.mkdir(parents=True, exist_ok=False)
    entries = [
        p for p in lab.STATE.iterdir() if p.name not in {"archives", "experiment.lock"}
    ]
    for path in entries:
        path.rename(destination / path.name)
    lab.save(
        destination / "archived.json",
        {
            "time": time.time(),
            "owner": receipt,
            "entries": sorted(p.name for p in entries),
        },
    )


def initialize():
    snapshot = inventory()
    if (lab.STATE / "CLOSED.json").exists():
        archive_closed(snapshot)
    path = lab.STATE / "owner.json"
    if path.exists():
        receipt = lab.owner()
        if receipt.get("root") != str(lab.ROOT):
            raise RuntimeError("ownership receipt does not match this checkout")
        owned(snapshot)
        return
    assert_absent(snapshot)
    if any(p.name not in {"archives", "experiment.lock"} for p in lab.STATE.iterdir()):
        raise RuntimeError("unowned local evidence requires diagnosis before setup")
    ports = {
        key: str(int(os.environ.get(key, default))) for key, default in PORTS.items()
    }
    if len(set(ports.values())) != len(ports) or any(
        not 1 <= int(v) <= 65535 for v in ports.values()
    ):
        raise ValueError("host ports must be distinct and between 1 and 65535")
    if int(os.environ.get("CUSTOMER_COUNT", "10000")) != 10000:
        raise ValueError("recovery workload requires the declared 10000 customers")
    lab.save(lab.STATE / "ports.json", ports)
    lab.save(
        path,
        {
            "project": lab.PROJECT,
            "owner": uuid.uuid4().hex,
            "root": str(lab.ROOT),
            "created_at": time.time(),
            "initial_containers": [r["Id"] for r in snapshot["containers"]],
            "initial_volumes": [v["Name"] for v in snapshot["volumes"]],
        },
    )
    lab.save(lab.STATE / "initial-runtime.json", snapshot)


def remember_resources():
    snapshot = inventory()
    path = lab.STATE / "resources.json"
    previous = json.loads(path.read_text()) if path.exists() else {"volumes": []}
    receipt = lab.owner()
    result = retained_history.custody(
        "remember",
        snapshot=custody_snapshot(snapshot),
        previous=previous["volumes"],
        initial=receipt["initial_volumes"],
        owner=receipt["owner"],
    )
    lab.save(path, result, replace=True)
    return snapshot


def build_workloads(*, force=False):
    _, reporter_sha = retained_history.require_reporter()
    path = lab.STATE / "build.json"
    if lab.STATE.resolve() != lab.STATE or path.is_symlink():
        raise RuntimeError("linked workload build receipt ancestry")
    prepare_workload.main()

    def check(mode, **fields):
        return retained_history.custody(mode, expected_sha=reporter_sha, **fields)

    def workload_source():
        tracked = lab.call(
            [
                "git",
                "ls-files",
                "-z",
                "--",
                "processor",
                "proto",
                "enrichment-observer/Dockerfile",
            ]
        ).split("\0")
        return check("workload-sources", tracked=list(filter(None, tracked)))

    sources = workload_source()
    receipt = json.loads(path.read_text()) if path.exists() else {}
    listing = lab.call(
        [
            "docker",
            "image",
            "ls",
            "--no-trunc",
            "--format",
            "{{.Repository}}:{{.Tag}} {{.ID}}",
        ]
    )
    if check(
        "reuse-workloads",
        force=force,
        receipt=receipt,
        listing=listing,
        **sources,
    ):
        if workload_source() != sources:
            raise RuntimeError("workload sources changed while checking image reuse")
        print(
            "Verified retained workload source and image IDs; no rebuild.", flush=True
        )
        return
    print(
        lab.compose(
            "--profile",
            "workloads",
            "build",
            "processor",
            "witness-producer",
            "source-reader",
            timeout=1800,
        ),
        flush=True,
    )
    inspections = {}
    for tag in check("workload-tags"):
        inspections[tag] = [
            {
                "Id": item["Id"],
                "Config": {"Labels": (item.get("Config", {}).get("Labels") or {})},
            }
            for item in json.loads(lab.call(["docker", "image", "inspect", tag]))
        ]
    built = check("record-workloads", inspections=inspections, **sources)
    if workload_source() != sources:
        raise RuntimeError("workload sources changed while building images")
    if lab.STATE.resolve() != lab.STATE or path.is_symlink():
        raise RuntimeError("linked workload build receipt ancestry")
    lab.save(path, built, replace=True)


def start_infrastructure():
    initialize()
    print(
        lab.compose(
            "up",
            "--detach",
            "--wait",
            "--wait-timeout",
            "300",
            *lab.BASE[:-1],
            timeout=600,
        ),
        flush=True,
    )
    remember_resources()


def topics():
    for name, policy in (
        ("orders", "delete"),
        ("orders.enriched", "delete"),
        ("pg.public.customers", "compact"),
    ):
        lab.cli(
            "kafka-topics.sh",
            "--create",
            "--if-not-exists",
            "--topic",
            name,
            "--partitions",
            "6",
            "--replication-factor",
            "3",
            "--config",
            "cleanup.policy=" + policy,
            "--config",
            "min.insync.replicas=2",
        )


def connector():
    port = lab.environment()["CONNECT_PORT"]
    config = (lab.ROOT / "connectors/postgres-customers.json").read_bytes()
    url = f"http://127.0.0.1:{port}/connectors/postgres-customers/config"
    request = urllib.request.Request(
        url, data=config, method="PUT", headers={"Content-Type": "application/json"}
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        json.load(response)

    def running():
        status = lab.connect_status()
        return (
            status
            if status["connector"]["state"] == "RUNNING"
            and status["tasks"]
            and all(task["state"] == "RUNNING" for task in status["tasks"])
            else None
        )

    lab.wait(running, "Debezium connector and task RUNNING", 180)


def processor_environment():
    ids = lab.compose("ps", "--all", "--quiet", "processor").splitlines()
    if not ids:
        path = lab.STATE / "processor.json"
        return json.loads(path.read_text()) if path.exists() else {}
    if len(ids) != 1:
        raise RuntimeError("ambiguous processor identity")
    env = dict(s.split("=", 1) for s in lab.inspect(ids[0])["Config"]["Env"])
    return {
        name: env[key]
        for name, key in (
            ("INPUT_TOPIC", "INPUT_TOPIC"),
            ("OUTPUT_TOPIC", "OUTPUT_TOPIC"),
            ("PROCESSOR_GROUP", "CONSUMER_GROUP"),
            ("TRANSACTIONAL_ID", "TRANSACTIONAL_ID"),
        )
    }


def configure():
    _, reporter_sha = control.order_report.require_reporter()
    _, retained_sha = control.retained_history.require_reporter()
    start_infrastructure()
    assert_no_live_workloads(owned(inventory()))
    build_workloads()
    lab.sql((lab.ROOT / "postgres/probe.sql").read_text())
    topics()
    connector()
    lab.compose(
        "up",
        "--no-build",
        "--detach",
        "--wait",
        "processor",
        extra=processor_environment(),
        timeout=180,
    )
    lab.save(lab.STATE / "processor.json", processor_environment(), replace=True)
    remember_resources()
    result = lab.wait(
        lambda: control.native(expected_sha=reporter_sha, retained_sha=retained_sha),
        "native RF3/ISR3, CDC and lookup readiness",
        300,
    )
    lab.save(lab.STATE / ("ready-" + str(time.time_ns()) + ".json"), result)
    if (lab.STATE / "cases").exists():
        lab.save(
            lab.STATE / ("reapply-verification-" + str(time.time_ns()) + ".json"),
            verify_history(),
        )


def verify_history():
    proofs = {}
    verifier = object.__new__(control.Experiment)
    for path in sorted((lab.STATE / "cases").glob("*/experiment.json")):
        root = path.parent
        metadata = json.loads(path.read_text())
        if metadata["owner"]["owner"] != lab.owner()["owner"]:
            raise RuntimeError("history belongs to a different fixture")
        if control.setup_only_failure(root):
            proofs[root.name] = {"setup_failure": True}
            continue
        if (
            (root / "failure.json").exists() or not (root / "result.json").exists()
        ) and not control.reconciled_failure(root):
            raise RuntimeError("unqualified history blocks teardown: " + root.name)
        proofs[root.name] = {
            side: verifier.verify(root.name, side) for side in ("source", "enriched")
        }
    control.check_negative()
    sql = probes.reconcile(lab.STATE, []) if (lab.STATE / "cases").exists() else {}
    return {"proofs": proofs, "postgres": sql}


def stop_process(rows, destination):
    _, reporter_sha = retained_history.require_reporter()
    running = [r["Id"] for r in rows if r["State"]["Running"]]
    if running:
        lab.call(["docker", "stop", "--time", "60", *running], timeout=180)
    stopped = [lab.inspect(r["Id"]) for r in rows]
    lab.save(destination, stopped)
    for previous, row in zip(rows, stopped, strict=True):
        # JVM shutdown hooks normally retain SIGTERM's 128+15 exit status.
        # Require native completion from this incarnation, never an older stop.
        log = subprocess.check_output(
            [
                "docker",
                "logs",
                "--timestamps",
                "--since",
                row["State"]["StartedAt"],
                row["Id"],
            ],
            cwd=lab.ROOT,
            env=lab.environment(),
            stderr=subprocess.STDOUT,
            timeout=30,
        )
        path = destination.with_name(destination.stem + "-" + row["Id"][:12] + ".log")
        with path.open("xb") as stream:
            stream.write(log)
            stream.flush()
            os.fsync(stream.fileno())
        directory = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        current = lab.inspect(row["Id"])
        if (
            current["Id"] != row["Id"]
            or current["State"] != row["State"]
            or current["RestartCount"] != row["RestartCount"]
        ):
            raise RuntimeError("container changed during shutdown log capture")
        if not clean_shutdown(previous, row, path, expected_sha=reporter_sha):
            raise RuntimeError(
                "unclean shutdown; stopped inspection and logs preserved"
            )


def clean_shutdown(previous, stopped, log, *, expected_sha=None):
    return retained_history.check(
        "shutdown",
        log,
        previous=previous,
        stopped=stopped,
        docker_timestamps=True,
        expected_sha=expected_sha,
    )["clean"]


def stop_application():
    lab.owner()
    rows = owned(inventory())
    assert_no_live_workloads(rows)
    active = [
        r
        for r in rows
        if r["Config"]["Labels"]["com.docker.compose.service"] == "processor"
    ]
    if not active:
        return
    lab.save(lab.STATE / "processor.json", processor_environment(), replace=True)
    report = verify_history()
    lab.save(lab.STATE / ("down-verification-" + str(time.time_ns()) + ".json"), report)
    stop_process(
        active, lab.STATE / ("processor-stopped-" + str(time.time_ns()) + ".json")
    )
    lab.compose("rm", "--force", "processor")


def remove_unreferenced(names):
    snapshot = inventory()
    selected = retained_history.custody(
        "unreferenced", snapshot=custody_snapshot(snapshot), names=list(names)
    )
    for name in selected:
        lab.call(["docker", "volume", "rm", name])


def remove_workload_images():
    references = (
        "kafka-enrichment-witness-producer:dev",
        "kafka-enrichment-observer:dev",
    )
    # These two explicit tags survive Compose's --rmi local option. The build
    # label and a positive all-container listing establish ownership and non-use.
    available = set(
        lab.call(
            ["docker", "image", "ls", "--format", "{{.Repository}}:{{.Tag}}"]
        ).splitlines()
    )
    removed = []
    for reference in references:
        if reference not in available:
            continue
        (image,) = json.loads(lab.call(["docker", "image", "inspect", reference]))
        result = retained_history.custody(
            "image",
            image={
                "Id": image["Id"],
                "Config": {
                    "Labels": {
                        "lab.example.system": (image["Config"].get("Labels") or {}).get(
                            "lab.example.system"
                        )
                    }
                },
            },
            reference=reference,
            containers=custody_rows(inventory()["containers"]),
        )
        # Authority covers this named tag, never another alias for its image.
        (current,) = json.loads(lab.call(["docker", "image", "inspect", reference]))
        if current["Id"] != result["id"]:
            raise RuntimeError("workload image tag changed before removal")
        lab.call(["docker", "image", "rm", reference])
        removed.append(result)
    return removed


def assert_no_live_workloads(rows):
    retained_history.custody("no-live", rows=custody_rows(rows), base=lab.BASE)


def teardown():
    lab.owner()
    if (lab.STATE / "CLOSED.json").exists():
        assert_absent(inventory())
        return
    before = remember_resources()
    assert_no_live_workloads(owned(before))
    report = verify_history()
    stamp = str(time.time_ns())
    lab.save(lab.STATE / ("teardown-verification-" + stamp + ".json"), report)
    rows = owned(before)
    for group in (
        ("processor",),
        ("connect-1", "connect-2"),
        tuple(f"kafka-broker-{i}" for i in range(1, 4)),
        ("postgres",),
        tuple(f"kafka-controller-{i}" for i in range(1, 4)),
    ):
        selected = [
            r
            for r in rows
            if r["Config"]["Labels"]["com.docker.compose.service"] in group
        ]
        stop_process(
            selected, lab.STATE / ("stopped-" + stamp + "-" + group[0] + ".json")
        )
    lab.compose(
        "--profile",
        "apps",
        "--profile",
        "workloads",
        "down",
        "--volumes",
        "--remove-orphans",
        "--rmi",
        "local",
        timeout=300,
    )
    resources = json.loads((lab.STATE / "resources.json").read_text())
    remove_unreferenced(resources["volumes"])
    removed_images = remove_workload_images()
    after = inventory()
    assert_absent(after, resources["volumes"])
    preserved = retained_history.custody(
        "preserved",
        before=custody_snapshot(before),
        after=custody_snapshot(after),
        names=resources["volumes"],
    )
    lab.save(
        lab.STATE / "CLOSED.json",
        {
            "time": time.time(),
            "owner": lab.owner(),
            "deleted_volumes": resources["volumes"],
            "removed_workload_images": removed_images,
            "foreign_containers": preserved["foreign_containers"],
            "foreign_volumes": preserved["foreign_volumes"],
            "histories_preserved": True,
        },
    )


def main():
    if sys.argv[1] in {"docker-up", "up", "down", "docker-down", "workload-images"}:
        retained_history.require_reporter()
        if (
            lab.STATE.resolve() != lab.STATE
            or (lab.STATE / "experiment.lock").is_symlink()
        ):
            raise RuntimeError("linked lifecycle state or lock")
    lab.STATE.mkdir(exist_ok=True)
    with (lab.STATE / "experiment.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        action = sys.argv[1]
        if action == "docker-up":
            start_infrastructure()
        elif action == "up":
            configure()
        elif action == "docker-down":
            teardown()
        elif action == "down":
            stop_application()
        else:
            lab.owner()
            if action == "kafka-topics":
                topics()
            elif action == "connector":
                connector()
            elif action == "probe-schema":
                lab.sql((lab.ROOT / "postgres/probe.sql").read_text())
            elif action == "workload-images":
                build_workloads(force=True)
            elif action == "verify-history":
                lab.save(
                    lab.STATE / ("history-" + str(time.time_ns()) + ".json"),
                    verify_history(),
                )
            elif action == "status":
                print(lab.compose("ps"))
                print(json.dumps(control.native(), indent=2))
            elif action == "logs":
                print(lab.compose("logs", "--tail=100", *lab.BASE))
            elif action == "cli":
                subprocess.run(
                    lab.COMPOSE
                    + ["exec", "postgres", "psql", "-U", "admin", "-d", "enrichment"],
                    cwd=lab.ROOT,
                    env=lab.environment(),
                    check=True,
                    timeout=3600,
                )
            else:
                raise ValueError("unknown lifecycle action")


if __name__ == "__main__":
    main()
