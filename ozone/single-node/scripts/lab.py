"""Minimal RATIS/ONE setup, exact S3 readback and example-owned teardown."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time
from completion import require_complete_writer

ROOT = Path(__file__).resolve().parents[1]
os.chdir(ROOT)
RESULTS = ROOT / "results"
RESULTS.mkdir(exist_ok=True)
PROJECT = "ozone-single-node"
IMAGE = "apache/ozone:2.2.2@sha256:7e1a0aeb319c834078f65a45ace78e78d2b39a298705a8659f65a83c6dc16998"
ROLES = ("init-storage", "scm", "om", "datanode", "gateway")
DC = ["docker", "compose", "--project-name", PROJECT, "--file", "compose.yaml"]
os.environ["LAB_UID"] = str(os.getuid())


def run(args, *, check=True, **kwargs):
    result = subprocess.run(args, text=True, check=False, **kwargs)
    if check:
        if result.returncode and kwargs.get("capture_output"):
            sys.stderr.write(result.stderr)
            sys.stderr.write(result.stdout)
        result.check_returncode()
    return result


endpoint = run(
    [
        "docker",
        "context",
        "inspect",
        "--format",
        '{{(index .Endpoints "docker").Host}}',
    ],
    capture_output=True,
).stdout.strip()
if not endpoint.startswith("unix://"):
    raise RuntimeError("Local Unix Docker endpoint required")
os.environ.pop("DOCKER_CONTEXT", None)
os.environ["DOCKER_HOST"] = endpoint


def compose(*args, **kwargs):
    return run([*DC, *args], **kwargs)


def admin(*args):
    return compose(
        "run", "--rm", "--no-deps", "admin", "ozone", *args, capture_output=True
    ).stdout.strip()


def workload(*args):
    return compose(
        "run", "--rm", "--no-deps", "workload", *args, capture_output=True
    ).stdout.strip()


def owner():
    receipt = json.loads((RESULTS / "owner.json").read_text())
    for role, cid in receipt.items():
        actual = compose(
            "ps", "--all", "--quiet", role, capture_output=True
        ).stdout.strip()
        if actual != cid:
            raise RuntimeError("Container differs from owned receipt")
    return receipt


def verify():
    owner()
    name = (RESULTS / "case").read_text().strip()
    directory = RESULTS / "cases" / name
    fixture = json.loads((directory / "fixture.json").read_text())
    require_complete_writer(
        fixture, json.loads((directory / "writer-done.json").read_text())
    )
    print(workload("verify", name))
    observed = json.loads(sorted(directory.glob("verify-*.json"))[-1].read_text())
    if (
        not observed["passed"]
        or observed["acknowledged"] != fixture["objects"]
        or observed["listed"] != fixture["objects"]
    ):
        raise RuntimeError("Full minimal corpus did not pass independent readback")
    digest = hashlib.sha256()
    for file in ["fixture.json", "writer.jsonl"]:
        digest.update((directory / file).read_bytes())
    return digest.hexdigest()


def main():
    action = sys.argv[1]
    if action == "docker-up":
        if (RESULTS / "owner.json").exists():
            owner()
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
                if run(args, capture_output=True).stdout.strip():
                    raise RuntimeError("Unreceipted example resources")
        run([sys.executable, "scripts/prepare.py"])
        context = ROOT / ".build/object-workload"
        inputs = [
            context / name
            for name in ("Cargo.toml", "Cargo.lock", "Dockerfile", ".dockerignore")
        ]
        inputs.extend(sorted((context / "src").glob("*.rs")))
        expected = "".join(
            f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.relative_to(context)}\n"
            for path in inputs
        )
        cached = run(
            [
                "docker",
                "run",
                "--pull",
                "never",
                "--rm",
                "--network",
                "none",
                "ozone-single-node-workload:local",
                "source",
            ],
            capture_output=True,
            check=False,
        )
        if cached.returncode or cached.stdout != expected:
            compose("build", "workload")
            cached = run(
                [
                    "docker",
                    "run",
                    "--pull",
                    "never",
                    "--rm",
                    "--network",
                    "none",
                    "ozone-single-node-workload:local",
                    "source",
                ],
                capture_output=True,
            )
        if cached.stdout != expected:
            raise RuntimeError(
                "Built workload source differs from the local Docker context"
            )
        run(["docker", "pull", IMAGE])
        compose("create", *ROLES)
        receipts = {
            role: compose(
                "ps", "--all", "--quiet", role, capture_output=True
            ).stdout.strip()
            for role in ROLES
        }
        if (RESULTS / "owner.json").exists() and receipts != owner():
            raise RuntimeError(
                "Setup recreated a receipted role; inspect retained state"
            )
        (RESULTS / "owner.json").write_text(json.dumps(receipts, indent=2) + "\n")
        compose("up", "--detach", *ROLES)
        end = time.monotonic() + 180
        while True:
            try:
                nodes = json.loads(admin("admin", "datanode", "list", "--json"))
                admin("sh", "volume", "list")
                ready = compose(
                    "exec",
                    "-T",
                    "gateway",
                    "nc",
                    "-z",
                    "localhost",
                    "8333",
                    capture_output=True,
                    check=False,
                )
                if (
                    len(nodes) == 1
                    and nodes[0]["healthState"] == "HEALTHY"
                    and ready.returncode == 0
                ):
                    break
            except (subprocess.CalledProcessError, json.JSONDecodeError):
                pass
            if time.monotonic() > end:
                raise TimeoutError(
                    "Native services did not become ready; state preserved"
                )
            time.sleep(2)
    elif action == "up":
        owner()
        if (RESULTS / "case").exists():
            verify()
            return
        buckets = json.loads(admin("sh", "bucket", "list", "/s3v"))
        if not any(value["name"] == "ozone-lab" for value in buckets):
            admin(
                "sh",
                "bucket",
                "create",
                "--layout",
                "obs",
                "--type",
                "RATIS",
                "--replication",
                "ONE",
                "/s3v/ozone-lab",
            )
        bucket = json.loads(admin("sh", "bucket", "info", "/s3v/ozone-lab"))
        if (
            bucket["bucketLayout"] != "OBJECT_STORE"
            or bucket["replicationConfig"]["replicationFactor"] != "ONE"
        ):
            raise RuntimeError("Minimal bucket differs from declared RATIS/ONE")
        (RESULTS / "effective-bucket.json").write_text(
            json.dumps(bucket, indent=2) + "\n"
        )
        name = workload("init", "10", "1024")
        (RESULTS / "case").write_text(name)
        (RESULTS / "cases" / name / "release-writer").touch()
        print(workload("writer", name, "0"))
        verify()
    elif action == "test":
        verify()
    elif action == "down":
        (RESULTS / "verified-down").write_text(verify())
    elif action == "docker-down":
        receipts = owner()
        if verify() != (RESULTS / "verified-down").read_text():
            raise RuntimeError("Witnesses changed after final verification")
        mounts = {
            mount["Name"]
            for cid in receipts.values()
            for mount in json.loads(
                run(["docker", "inspect", cid], capture_output=True).stdout
            )[0]["Mounts"]
            if mount["Type"] == "volume"
        }
        compose("--profile", "tools", "down", "--volumes", "--remove-orphans")
        remaining = set(
            run(
                ["docker", "volume", "ls", "--format", "{{.Name}}"], capture_output=True
            ).stdout.splitlines()
        )
        if mounts & remaining:
            raise RuntimeError("Owned volumes remain after cleanup")
        report = {
            "ozone": "2.2.2",
            "layout": "OBJECT_STORE",
            "replication": "RATIS/ONE",
            "acknowledged_objects": 10,
            "value_bytes_each": 1024,
            "exact_body_readback": True,
            "benchmarked": False,
            "owned_volumes_removed": True,
        }
        (ROOT / "reports/SMOKE.json").write_text(json.dumps(report, indent=2) + "\n")
        retired = RESULTS / "retired" / str(time.time_ns())
        retired.mkdir(parents=True)
        for name in ["cases", "case", "owner.json", "verified-down"]:
            (RESULTS / name).rename(retired / name)
    elif action == "status":
        owner()
        compose("ps", "--all")
    else:
        raise ValueError(action)


if __name__ == "__main__":
    lock = RESULTS / "controller-lock"
    lock.mkdir()
    try:
        main()
    finally:
        lock.rmdir()
