"""Ozone compose lab: example-owned local lab."""

import json
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
RESULTS = ROOT / "results"
PROJECT = "ozone-s3-recovery"
IMAGE = "apache/ozone:2.2.2@sha256:7e1a0aeb319c834078f65a45ace78e78d2b39a298705a8659f65a83c6dc16998"
ROLES = [
    "scm1",
    "scm2",
    "scm3",
    "om1",
    "om2",
    "om3",
    "dn1",
    "dn2",
    "dn3",
    "dn4",
    "gateway",
]
os.chdir(ROOT)
os.environ["COMPOSE_PROJECT_NAME"] = PROJECT
os.environ["LAB_UID"] = str(os.getuid())


def command(args, *, capture=False, check=True):
    result = subprocess.run(args, text=True, capture_output=capture, check=False)
    if check and result.returncode:
        if capture:
            sys.stderr.write(result.stdout or "")
            sys.stderr.write(result.stderr or "")
        result.check_returncode()
    return result


endpoint = command(
    [
        "docker",
        "context",
        "inspect",
        "--format",
        '{{(index .Endpoints "docker").Host}}',
    ],
    capture=True,
).stdout.strip()
if not endpoint.startswith("unix://"):
    raise SystemExit("Local Unix Docker endpoint required")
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


def compose(*args, **kwargs):
    return command([*DC, *args], **kwargs)


def admin(*args):
    return compose(
        "run", "--rm", "--no-deps", "admin", "ozone", *args, capture=True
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
    receipt = json.loads((RESULTS / "ownership.json").read_text())
    for role, cid in receipt.items():
        actual = compose("ps", "--all", "--quiet", role, capture=True).stdout.strip()
        if actual != cid or inspect(cid)["Config"]["Labels"].get(
            "com.docker.compose.project.working_dir"
        ) != str(ROOT):
            raise RuntimeError(f"Ownership mismatch for {role}")
    return receipt


def no_actors():
    for role in ("writer", "live-reader", "verifier", "admin"):
        found = command(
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
        if found:
            raise RuntimeError(f"Live {role} prevents lifecycle operation")


def workload(*args):
    return compose(
        "run", "--rm", "--no-deps", "verifier", *args, capture=True
    ).stdout.strip()
