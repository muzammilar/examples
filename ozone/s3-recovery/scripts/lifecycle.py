"""Ozone lifecycle: example-owned local lab."""

import json
import time
from compose_lab import (
    IMAGE,
    PROJECT,
    RESULTS,
    ROLES,
    ROOT,
    admin,
    command,
    compose,
    inspect,
    no_actors,
    owner,
    save,
)
from evidence import verify_all


def bootstrap():
    anonymous = ROOT / ".build/anonymous-docker"
    anonymous.mkdir(parents=True, exist_ok=True)
    (anonymous / "config.json").write_text("{}\n")
    command(["docker", "--config", str(anonymous), "pull", IMAGE])
    if (RESULTS / "ownership.json").exists():
        owner()
        no_actors()
    else:
        for resource in ("container", "volume", "network"):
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
                raise RuntimeError(
                    "Unreceipted project resources; inspect before adoption"
                )
        compose("create", "init-storage", *ROLES)
        save(
            RESULTS / "ownership.json",
            {
                role: compose(
                    "ps", "--all", "--quiet", role, capture=True
                ).stdout.strip()
                for role in ["init-storage", *ROLES]
            },
        )
    compose("up", "--detach", *ROLES)
    owner()
    # Readiness is native RPC membership/safe-mode proof, not Docker 'running'.
    deadline = time.monotonic() + 240
    while True:
        running = all(
            inspect(cid)["State"]["Running"]
            for role, cid in owner().items()
            if role != "init-storage"
        )
        if not running:
            compose("logs", "--tail", "15")
            raise RuntimeError("Native role exited during bootstrap; state retained")
        result = compose(
            "run",
            "--rm",
            "--no-deps",
            "admin",
            "sh",
            "-ec",
            "for host in om1 om2 om3; do nc -z -w 1 $host 9862; done; for host in scm1 scm2 scm3; do nc -z -w 1 $host 9860; done",
            capture=True,
            check=False,
        )
        if result.returncode == 0:
            break
        if time.monotonic() > deadline:
            raise TimeoutError("Native RPC sockets did not become ready")
        time.sleep(2)
    for role, args in (
        ("om", ["admin", "om", "roles", "--service-id", "omservice", "--json"]),
        ("scm", ["admin", "scm", "roles", "--service-id", "scmservice", "--json"]),
        ("datanodes", ["admin", "datanode", "list", "--json"]),
    ):
        text = admin(*args)
        (RESULTS / f"bootstrap-{role}.log").write_text(text + "\n")
        print(role, text)


def provision():
    owner()
    no_actors()
    buckets = json.loads(admin("sh", "bucket", "list", "/s3v"))
    if not any(bucket["name"] == "ozone-lab" for bucket in buckets):
        admin(
            "sh",
            "bucket",
            "create",
            "--layout",
            "obs",
            "--type",
            "RATIS",
            "--replication",
            "THREE",
            "/s3v/ozone-lab",
        )
    bucket = json.loads(admin("sh", "bucket", "info", "/s3v/ozone-lab"))
    if (
        bucket["bucketLayout"] != "OBJECT_STORE"
        or bucket["replicationConfig"]["replicationFactor"] != "THREE"
        or bucket["replicationConfig"]["replicationType"] != "RATIS"
    ):
        raise RuntimeError(
            "Native bucket contract differs from OBJECT_STORE/RATIS/THREE"
        )
    (RESULTS / "effective-bucket.json").write_text(json.dumps(bucket, indent=2) + "\n")
    config_dir = RESULTS / "effective-config"
    config_dir.mkdir(exist_ok=True)
    for role in ROLES:
        text = compose(
            "exec", "-T", role, "cat", "/etc/hadoop/ozone-site.xml", capture=True
        ).stdout
        (config_dir / f"{role}.xml").write_text(text)


def native_cgroups():
    values = {}
    for role, cid in owner().items():
        state = inspect(cid)["State"]
        if role == "init-storage" or not state["Running"]:
            continue
        io = compose(
            "exec", "-T", role, "cat", "/sys/fs/cgroup/io.stat", capture=True
        ).stdout
        values[role] = {
            "container_id": cid,
            "started_at": state["StartedAt"],
            "observed_at_ns": time.time_ns(),
            "io_stat": io,
        }
    return values


def finish_workload():
    owner()
    no_actors()
    proof = verify_all()
    (RESULTS / "verified-teardown").write_text(proof)
    compose("rm", "--force", "writer", "live-reader", "verifier", "admin")
