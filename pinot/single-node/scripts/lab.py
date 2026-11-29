"""One Pinot server with explicit native control hosts and a three-row oracle."""

import csv
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
RESULTS = ROOT / "results"
RESULTS.mkdir(exist_ok=True)
PROJECT = "pinot-single-node"
DC = [
    "docker",
    "compose",
    "--project-name",
    PROJECT,
    "--file",
    str(ROOT / "compose.yaml"),
]
IMAGE = "apachepinot/pinot:1.6.0@sha256:922d95a946546b377e9e7a8c208e138bdc91c904d2d6397a89a64a6593c03915"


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


def compose(*args, **kwargs):
    return run([*DC, *args], **kwargs)


def owner():
    for role, cid in json.loads((RESULTS / "owner").read_text()).items():
        actual = compose(
            "ps", "--all", "--quiet", role, capture_output=True
        ).stdout.strip()
        if cid != actual:
            raise RuntimeError("Container differs from owned receipt")


def http(path, body=None, method="GET"):
    args = [
        "exec",
        "-T",
        "controller",
        "curl",
        "--max-time",
        "10",
        "-fsS",
        "-X",
        method,
        "-H",
        "Content-Type: application/json",
    ]
    if body is not None:
        args += ["--data", json.dumps(body)]
    args.append("http://" + path)
    text = compose(*args, capture_output=True).stdout
    try:
        return json.loads(text)
    except json.JSONDecodeError:
        if path.endswith("/health"):
            return text
        raise


def verify():
    owner()
    with (ROOT / "deploy/orders.csv").open() as file:
        expected = [
            [int(row["order_id"]), row["customer"], int(row["amount"])]
            for row in csv.DictReader(file)
        ]
    deadline = time.monotonic() + 60
    while True:
        response = http(
            "broker:8099/query/sql",
            {
                "sql": "SELECT order_id, customer, amount FROM orders ORDER BY order_id LIMIT 10"
            },
            "POST",
        )
        if (
            not response.get("exceptions")
            and response.get("resultTable", {}).get("rows") == expected
        ):
            break
        if time.monotonic() > deadline:
            raise RuntimeError(f"Exact input/output mismatch: {response}")
        time.sleep(1)
    (RESULTS / "verified.json").write_text(json.dumps(response, indent=2) + "\n")
    print("Verified every field of all three input rows")


def main():
    action = sys.argv[1]
    if action == "docker-up":
        if (RESULTS / "owner").exists():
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
                    raise RuntimeError(
                        f"Unreceipted example {resource}; inspect retained state"
                    )
        run(["docker", "pull", IMAGE])
        run(
            [
                "docker",
                "pull",
                "zookeeper:3.9.7@sha256:23f7fe549a6be53e39f9bf90cfa82542b4c7df8e8a19374ce4f3625cd11fa86b",
            ]
        )
        roles = ("zookeeper", "controller", "broker", "server")
        compose("create", *roles)
        (RESULTS / "owner").write_text(
            json.dumps(
                {
                    role: compose(
                        "ps", "--all", "--quiet", role, capture_output=True
                    ).stdout.strip()
                    for role in roles
                },
                indent=2,
            )
        )
        compose("up", "--detach", *roles)
        end = time.monotonic() + 180
        while True:
            try:
                http("controller:9000/health")
                http("broker:8099/health")
                inventory = http("controller:9000/instances")
                if (
                    sum(name.startswith("Server_") for name in inventory["instances"])
                    != 1
                ):
                    raise RuntimeError("Waiting for exactly one Pinot server")
                break
            except (subprocess.CalledProcessError, json.JSONDecodeError, RuntimeError):
                if time.monotonic() > end:
                    raise TimeoutError(
                        "Native services did not become ready; preserve logs"
                    )
                time.sleep(2)
    elif action == "up":
        owner()
        if "orders" not in http("controller:9000/tables").get("tables", []):
            compose(
                "run",
                "--rm",
                "--no-deps",
                "admin",
                "AddTable",
                "-schemaFile",
                "/input/schema.json",
                "-tableConfigFile",
                "/input/table.json",
                "-controllerHost",
                "controller",
                "-controllerPort",
                "9000",
                "-exec",
            )
            compose(
                "run",
                "--rm",
                "--no-deps",
                "admin",
                "LaunchDataIngestionJob",
                "-jobSpecFile",
                "/input/job.yaml",
            )
        verify()
    elif action == "test":
        verify()
    elif action == "down":
        verify()
        http("controller:9000/tables/orders?type=OFFLINE", method="DELETE")
        (RESULTS / "verified-down").write_text(
            hashlib.sha256((ROOT / "deploy/orders.csv").read_bytes()).hexdigest()
        )
    elif action == "docker-down":
        if not (RESULTS / "verified-down").exists():
            raise RuntimeError("Run verified down before deleting infrastructure")
        if (RESULTS / "verified-down").read_text() != hashlib.sha256(
            (ROOT / "deploy/orders.csv").read_bytes()
        ).hexdigest():
            raise RuntimeError("Source changed after final verification")
        if compose("ps", "--all", "--quiet", capture_output=True).stdout.strip():
            owner()
        # Include the one-shot admin profile: its generated-segment volume belongs
        # to this example even after the admin container has exited. Repeatable after
        # an interrupted teardown, once the immutable source proof is established.
        compose("--profile", "tools", "down", "--volumes", "--remove-orphans")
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
                raise RuntimeError(f"Owned {resource} remains after teardown")
        (ROOT / "reports/SMOKE.json").write_text(
            json.dumps(
                {
                    "pinot": "1.6.0",
                    "rows": 3,
                    "columns": 3,
                    "exact_fields": True,
                    "benchmarked": False,
                    "shape": "one Pinot server, controller, broker and ZooKeeper; no replication/HA",
                },
                indent=2,
            )
            + "\n"
        )
        retired = RESULTS / "retired" / str(time.time_ns())
        retired.mkdir(parents=True)
        for name in ("owner", "verified-down", "verified.json"):
            (RESULTS / name).rename(retired / name)
    elif action == "status":
        owner()
        compose("ps")
    else:
        raise ValueError(action)


if __name__ == "__main__":
    lock = RESULTS / "controller-lock"
    lock.mkdir()
    try:
        main()
    finally:
        lock.rmdir()
