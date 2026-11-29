"""Small single-writer demonstration; no performance or HA qualification."""

import json
import os
from pathlib import Path
import subprocess
import sys
import time
from completion import require_complete_writer

ROOT = Path(__file__).resolve().parents[1]
os.chdir(ROOT)
os.environ["LAB_UID"] = str(os.getuid())
RESULTS = ROOT / "results"
RESULTS.mkdir(exist_ok=True)
PROJECT = "slatedb-single-node"
DC = ["docker", "compose", "--project-name", PROJECT, "--file", "compose.yaml"]


def run(args, **kwargs):
    return subprocess.run(args, text=True, check=True, **kwargs)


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
    raise RuntimeError("A local Unix Docker endpoint is required")
os.environ.pop("DOCKER_CONTEXT", None)
os.environ["DOCKER_HOST"] = endpoint
os.environ["KIND_EXPERIMENTAL_PROVIDER"] = "docker"


def workload(*args):
    return run(
        [*DC, "run", "--rm", "--no-deps", "verifier", *args], capture_output=True
    ).stdout.strip()


def owner():
    actual = run(
        [*DC, "ps", "--all", "--quiet", "object-store"], capture_output=True
    ).stdout.strip()
    if actual != (RESULTS / "backend-id").read_text().strip():
        raise RuntimeError("Backend differs from owned receipt")


def verify():
    owner()
    name = (RESULTS / "case").read_text().strip()
    directory = RESULTS / "cases" / name
    fixture = json.loads((directory / "fixture.json").read_text())
    require_complete_writer(
        fixture, json.loads((directory / "done-a.json").read_text())
    )
    observed = json.loads(workload("verify", name))
    if (
        not observed["passed"]
        or observed["acknowledged"] != fixture["rows"]
        or observed["stored_keys"] != fixture["rows"]
    ):
        raise RuntimeError("Full minimal corpus did not pass independent readback")
    print(json.dumps(observed))


def main():
    action = sys.argv[1]
    if action == "docker-up":
        if not (RESULTS / "backend-id").exists():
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
                    raise RuntimeError(
                        f"Unreceipted example {resource}; inspect retained state"
                    )
        else:
            owner()
        run([sys.executable, "scripts/prepare.py"])
        run([*DC, "build", "verifier"])
        run(
            [
                "docker",
                "pull",
                "chrislusf/seaweedfs:4.55@sha256:7ca46aeae2f223b37e5d91593c17ab37738eec6df6ab69b48a0487f7643342b9",
            ]
        )
        run([*DC, "up", "--detach", "--wait", "object-store"])
        cid = run([*DC, "ps", "--quiet", "object-store"], capture_output=True).stdout
        (RESULTS / "backend-id").write_text(cid)
    elif action == "up":
        owner()
        if (RESULTS / "case").exists():
            verify()
        else:
            for statement in [
                "fs.configure -locationPrefix=/buckets/slatedb-lab -replication=000 -fsync=true -volumeGrowthCount=1 -apply",
                "s3.bucket.create -name=slatedb-lab -owner=slatedb-lab",
            ]:
                run(
                    [
                        *DC,
                        "exec",
                        "-T",
                        "object-store",
                        "weed",
                        "shell",
                        "-master=object-store:9333",
                        "-filer=object-store:8888",
                    ],
                    input=statement + "\n",
                )
            name = workload("init", "100", "1024", "10")
            (RESULTS / "case").write_text(name)
            print(workload("writer", name, "a"))
            verify()
    elif action == "test":
        verify()
    elif action == "down":
        verify()
        (RESULTS / "verified-teardown").write_text((RESULTS / "case").read_text())
        run([*DC, "rm", "--force", "verifier"])
    elif action == "docker-down":
        verify()
        if (RESULTS / "verified-teardown").read_text() != (
            RESULTS / "case"
        ).read_text():
            raise RuntimeError("Missing teardown proof")
        run([*DC, "--profile", "tools", "down", "--volumes", "--remove-orphans"])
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
                raise RuntimeError(f"Owned {resource} remains after cleanup")
        report = {
            "slatedb": "0.18.1",
            "shape": "single writer over one local SeaweedFS",
            "keys": 100,
            "value_bytes": 1024,
            "correctness": "all acknowledged bodies exactly verified",
            "benchmarked": False,
            "cleaned": True,
        }
        (ROOT / "reports/SMOKE.json").write_text(json.dumps(report, indent=2) + "\n")
        retired = RESULTS / "retired" / str(time.time_ns())
        retired.mkdir(parents=True)
        for name in ("cases", "case", "backend-id", "verified-teardown"):
            (RESULTS / name).rename(retired / name)
    elif action == "status":
        owner()
        run([*DC, "ps"])
    else:
        raise ValueError(action)


if __name__ == "__main__":
    lock = RESULTS / "controller-lock"
    lock.mkdir()
    try:
        main()
    finally:
        lock.rmdir()
