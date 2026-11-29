"""Pinot-owned Kubernetes API helpers and workload Pods."""

import json
import os
from pathlib import Path
import shlex
import subprocess
import time

ROOT = Path(__file__).resolve().parents[1]
RESULTS = ROOT / "results"
RESULTS.mkdir(exist_ok=True)
os.chdir(ROOT)
CLUSTER = "pinot-helm"
WORKER = CLUSTER + "-worker"
WORKERS = [WORKER, CLUSTER + "-worker2", CLUSTER + "-worker3"]
KUBECONFIG = RESULTS / "kubeconfig"
os.environ["KUBECONFIG"] = str(KUBECONFIG)
KUBE = shlex.split(os.environ["KUBECTL"])
if "--context" not in KUBE or KUBE[KUBE.index("--context") + 1] != "kind-" + CLUSTER:
    raise RuntimeError("Explicit owned kind context required")
IMAGE = "pinot-kubernetes-workload:local"


def run(args, *, check=True, **kwargs):
    return subprocess.run(args, text=True, check=check, **kwargs)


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


def load_image(image, nodes):
    arch = run(
        ["docker", "version", "--format", "{{.Server.Arch}}"], capture_output=True
    ).stdout.strip()
    for node in nodes:
        exported = subprocess.Popen(
            ["docker", "save", "--platform", "linux/" + arch, image],
            stdout=subprocess.PIPE,
        )
        imported = subprocess.run(
            [
                "docker",
                "exec",
                "-i",
                node,
                "ctr",
                "--namespace",
                "k8s.io",
                "images",
                "import",
                "--platform",
                "linux/" + arch,
                "--digests",
                "--base-name",
                (
                    "docker.io/library/pinot-kubernetes-workload"
                    if image == IMAGE
                    else image.split("@", 1)[0]
                ),
                "-",
            ],
            stdin=exported.stdout,
        )
        exported.stdout.close()
        if exported.wait() or imported.returncode:
            raise RuntimeError("Native image import failed; preserve cluster")


def kube(*args, **kwargs):
    return run([*KUBE, *args], **kwargs)


def save(name, value):
    path = RESULTS / name
    with path.open("x") as file:
        json.dump(value, file, indent=2)
        file.write("\n")


def apply(document):
    kube("apply", "-f", "-", input=json.dumps(document))


def owner():
    receipt = json.loads((RESULTS / "cluster-owner.json").read_text())
    nodes = run(
        ["kind", "get", "nodes", "--name", CLUSTER], capture_output=True
    ).stdout.splitlines()
    actual = {
        name: json.loads(run(["docker", "inspect", name], capture_output=True).stdout)[
            0
        ]["Id"]
        for name in nodes
    }
    if actual != receipt:
        raise RuntimeError("Cluster differs from owned node receipt")


def pod(name, args, node=WORKER, extra_env=None, image=None, command=None):
    document = {
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": name,
            "namespace": "pinot-lab",
            "labels": {"app": "delivery-workload"},
        },
        "spec": {
            "nodeSelector": {"kubernetes.io/hostname": node},
            "restartPolicy": "Never",
            "terminationGracePeriodSeconds": 20,
            "tolerations": [
                {
                    "key": key,
                    "operator": "Exists",
                    "effect": "NoExecute",
                    "tolerationSeconds": 600,
                }
                for key in [
                    "node.kubernetes.io/not-ready",
                    "node.kubernetes.io/unreachable",
                ]
            ],
            "securityContext": {"runAsUser": os.getuid(), "runAsGroup": 0},
            "containers": [
                {
                    "name": "workload",
                    "image": IMAGE,
                    "imagePullPolicy": "Never",
                    "args": list(args),
                    "resources": {
                        "requests": {"cpu": "100m", "memory": "256Mi"},
                        "limits": {"cpu": "1", "memory": "1Gi"},
                    },
                    "securityContext": {
                        "allowPrivilegeEscalation": False,
                        "capabilities": {"drop": ["ALL"]},
                    },
                    "env": [
                        {"name": name, "value": value}
                        for name, value in {
                            "AWS_EC2_METADATA_DISABLED": "true",
                            "AWS_CONFIG_FILE": "/dev/null",
                            "AWS_SHARED_CREDENTIALS_FILE": "/dev/null",
                        }.items()
                    ],
                    "volumeMounts": [
                        {"name": "journal", "mountPath": "/journal"},
                        {"name": "config", "mountPath": "/config", "readOnly": True},
                    ],
                }
            ],
            "automountServiceAccountToken": False,
            "volumes": [
                {
                    "name": "journal",
                    "hostPath": {"path": "/journal", "type": "Directory"},
                }
            ],
        },
    }
    container = document["spec"]["containers"][0]
    if image is not None:
        container["image"] = image
    if command is not None:
        container["command"] = command
    container["env"].extend(
        {"name": name, "value": str(value)} for name, value in (extra_env or {}).items()
    )
    document["spec"]["volumes"].append(
        {"name": "config", "configMap": {"name": "delivery-config"}}
    )
    apply(document)


def finish(name):
    deadline = time.monotonic() + 240
    while True:
        state = json.loads(
            kube("get", "pod", name, "-o", "json", capture_output=True).stdout
        )
        phase = state["status"]["phase"]
        if phase in ("Succeeded", "Failed"):
            logs = kube("logs", name, capture_output=True).stdout
            save(f"pod-{name}.json", state)
            (RESULTS / f"pod-{name}.log").write_text(logs)
            if phase != "Succeeded":
                raise RuntimeError(f"Failed workload {name}; Pod/history retained")
            return logs.strip()
        if time.monotonic() > deadline:
            raise TimeoutError(
                f"Pod {name} exceeded deadline; preserve ambiguous effects"
            )
        time.sleep(0.5)


def workload(*args):
    name = "tool-" + str(time.time_ns())
    pod(name, args)
    output = finish(name)
    kube("delete", "pod", name, "--wait=true", capture_output=True)
    return output
