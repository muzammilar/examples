"""Owned kind lifecycle and native SlateDB workload Pods; no cloud providers."""

import json
import hashlib
import os
from pathlib import Path
import shlex
import subprocess
import time

ROOT = Path(__file__).resolve().parents[1]
RESULTS = ROOT / "results"
RESULTS.mkdir(exist_ok=True)
os.chdir(ROOT)
CLUSTER = "slatedb-application"
CTX = "kind-" + CLUSTER
KUBECONFIG = RESULTS / "kubeconfig"
os.environ["KUBECONFIG"] = str(KUBECONFIG)
KUBE = shlex.split(os.environ["KUBECTL"])
if "--context" not in KUBE or KUBE[KUBE.index("--context") + 1] != CTX:
    raise RuntimeError("Explicit example context required")
NODE = "kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5"
BACKEND = "chrislusf/seaweedfs:4.55@sha256:7ca46aeae2f223b37e5d91593c17ab37738eec6df6ab69b48a0487f7643342b9"
IMAGE = "slatedb-kubernetes-workload:local"
WORKER = CLUSTER + "-worker"
SECOND = CLUSTER + "-worker2"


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


def backend_image():
    arch = run(
        ["docker", "version", "--format", "{{.Server.Arch}}"], capture_output=True
    ).stdout.strip()
    digest = {
        "arm64": "1d857dc0ff7f0829e5f0228c7dd8d6907b4d1e7b01b553eb5c05c17c9a9a7b49",
        "amd64": "340bc0cbb1eb0da6472bd45a7225dd9a48bae6d72771c98ead52200b5abd4352",
    }[arch]
    return "chrislusf/seaweedfs:4.55@sha256:" + digest


def load_image(image, nodes):
    if image == IMAGE:
        base_name = "docker.io/library/slatedb-kubernetes-workload"
    elif image.startswith("chrislusf/seaweedfs:"):
        base_name = "docker.io/chrislusf/seaweedfs"
    else:
        raise ValueError("Only this example's backend/workload images may be imported")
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
                base_name,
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


def pod(name, args, node=WORKER):
    apply(
        {
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {
                "name": name,
                "namespace": "slatedb-lab",
                "labels": {"app": "slatedb-workload"},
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
                            "limits": {"cpu": "1", "memory": "768Mi"},
                        },
                        "securityContext": {
                            "allowPrivilegeEscalation": False,
                            "capabilities": {"drop": ["ALL"]},
                        },
                        "env": [
                            {"name": name, "value": value}
                            for name, value in {
                                "S3_ENDPOINT": "http://object-store:8333",
                                "AWS_EC2_METADATA_DISABLED": "true",
                                "AWS_CONFIG_FILE": "/dev/null",
                                "AWS_SHARED_CREDENTIALS_FILE": "/dev/null",
                            }.items()
                        ],
                        "volumeMounts": [{"name": "journal", "mountPath": "/journal"}],
                    }
                ],
                "volumes": [
                    {
                        "name": "journal",
                        "hostPath": {"path": "/journal", "type": "Directory"},
                    }
                ],
            },
        }
    )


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


def verify_all():
    count = 0
    for path in sorted((RESULTS / "cases").glob("*/a.jsonl")):
        status = path.parent / "case-status.json"
        control = (
            (RESULTS / "control-case").read_text().strip()
            if (RESULTS / "control-case").exists()
            else None
        )
        if status.exists():
            result = json.loads(status.read_text())
            if not result["passed"]:
                if (
                    result.get("pre_input_failure")
                    and path.stat().st_size == 0
                    and not (path.parent / "opened-a.json").exists()
                ):
                    # Failed DB initialization has no invoked user data. Preserve
                    # it as failed; it cannot substitute for a passing trial.
                    continue
                raise RuntimeError("Failed source case blocks qualification")
        elif path.parent.name != control or not (path.parent / "done-a.json").exists():
            raise RuntimeError(
                "Incomplete source case blocks qualification; do not reseed"
            )
        print(workload("verify", path.parent.name))
        count += 1
    if not count:
        raise RuntimeError("No acknowledged case to verify")


def source_digest(cases=None):
    cases = RESULTS / "cases" if cases is None else cases
    result = hashlib.sha256()
    for path in sorted(cases.glob("*/*")):
        if path.name in ("fixture.json", "a.jsonl", "b.jsonl", "case-status.json"):
            result.update(str(Path("cases") / path.relative_to(cases)).encode())
            result.update(path.read_bytes())
    return result.hexdigest()
