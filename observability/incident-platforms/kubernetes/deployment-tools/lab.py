"""Local commands and ownership for one linked Kubernetes example, never siblings."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import urllib.request

from evidence_check import digest, preflight, private_context

ROOT = Path(os.environ["INCIDENT_LAB_DIR"]).resolve(strict=True)
if ROOT != Path.cwd().resolve(strict=True):
    raise RuntimeError("Incident lab directory differs from the current example")
CONFIG = json.loads((ROOT / "deploy/lab.json").read_text())
CLUSTER = CONFIG["cluster"]
CONTEXT = "kind-" + CLUSTER
NAMESPACE = CONFIG["namespace"]
if CLUSTER != CONFIG["system"] + "-incident" or ROOT.name != CONFIG["system"]:
    raise RuntimeError("Unexpected example/cluster identity")
RESULTS = ROOT / "results"
if RESULTS.is_symlink() or (RESULTS / "kubeconfig").is_symlink():
    raise RuntimeError("Expected private unlinked kind state and kubeconfig")
RESULTS.mkdir(exist_ok=True)
os.environ["KUBECONFIG"] = str(RESULTS / "kubeconfig")
for kind in ["CACHE", "CONFIG", "DATA"]:
    os.environ["HELM_" + kind + "_HOME"] = str(
        ROOT / ".build" / ("helm-" + kind.lower())
    )
KUBECTL = ["kubectl", "--kubeconfig", str(RESULTS / "kubeconfig"), "--context", CONTEXT]
HELM = [
    "helm",
    "--kubeconfig",
    str(RESULTS / "kubeconfig"),
    "--kube-context",
    CONTEXT,
    "--namespace",
    NAMESPACE,
]
NODE_IMAGE = "kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5"


def run(arguments, *, check=True, timeout=660, input=None):
    result = subprocess.run(
        arguments,
        cwd=ROOT,
        text=True,
        input=input,
        capture_output=True,
        timeout=timeout,
    )
    if check and result.returncode:
        raise RuntimeError(
            "Command failed: "
            + repr(arguments)
            + "\n"
            + (result.stdout + result.stderr)[-4000:]
        )
    return result


endpoint = run(
    ["docker", "context", "inspect", "--format", '{{(index .Endpoints "docker").Host}}']
).stdout.strip()
if not endpoint.startswith("unix://"):
    raise RuntimeError("Local Unix Docker endpoint required")
os.environ.pop("DOCKER_CONTEXT", None)
os.environ["DOCKER_HOST"] = endpoint
os.environ["KIND_EXPERIMENTAL_PROVIDER"] = "docker"
DOCKER = ["docker", "--host", endpoint]


def kubectl(*arguments, check=True, input=None):
    return run(
        [*KUBECTL, "--namespace", NAMESPACE, *arguments], check=check, input=input
    )


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(path.suffix + ".next")
    with temporary.open("w") as file:
        json.dump(value, file, indent=2)
        file.write("\n")
        file.flush()
        os.fsync(file.fileno())
    temporary.replace(path)


def node(*, require_receipt=True):
    preflight(ROOT)
    names = run(["kind", "get", "nodes", "--name", CLUSTER]).stdout.split()
    if names != [CLUSTER + "-control-plane"]:
        raise RuntimeError("Expected this lab's single owned kind node")
    row = json.loads(run([*DOCKER, "inspect", names[0]]).stdout)[0]
    if row["Config"]["Labels"].get("io.x-k8s.kind.cluster") != CLUSTER:
        raise RuntimeError("Foreign kind node")
    receipt_path = RESULTS / "cluster-owner.json"
    receipt_sha = None
    if require_receipt:
        receipt_sha = digest(receipt_path)
        receipt = json.loads(receipt_path.read_text())
        if receipt["container_id"] != row["Id"] or receipt["context"] != CONTEXT:
            raise RuntimeError("Kind node differs from creation receipt")
    config = RESULTS / "kubeconfig"
    expected = digest(config)
    local = json.loads(run([*KUBECTL, "config", "view", "--output=json"]).stdout)
    ports = (
        row["NetworkSettings"].get("Ports", {}).get("6443/tcp")
        or row["HostConfig"]["PortBindings"]["6443/tcp"]
    )
    private_context(ROOT, local, CONTEXT, ports)
    if digest(config) != expected:
        raise RuntimeError("Private kubeconfig changed during node admission")
    if receipt_sha is not None and digest(receipt_path) != receipt_sha:
        raise RuntimeError("Node creation receipt changed during admission")
    return row


def witnesses():
    return {
        str(path.relative_to(RESULTS)): digest(path)
        for path in sorted((RESULTS / "cases").rglob("*"))
        if path.is_file()
        and path.name
        in {"fixture.json", "requests.jsonl", "fenced.json", "status.json"}
    }


def chart(release):
    path = ROOT / ".build/charts" / (release["name"] + ".tgz")
    path.parent.mkdir(parents=True, exist_ok=True)
    if not path.exists():
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with opener.open(release["url"], timeout=60) as response:
            body = response.read(32 * 2**20 + 1)
        if len(body) > 32 * 2**20:
            raise RuntimeError("Chart exceeds bounded download")
        path.write_bytes(body)
    if hashlib.sha256(path.read_bytes()).hexdigest() != release["sha256"]:
        raise RuntimeError("Pinned chart checksum differs")
    return path
