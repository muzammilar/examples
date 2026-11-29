"""Pinned official Helm deployment and local Kafka dependency."""

import hashlib
import json
import os
import shlex
import sys
import time
from pods import (
    ROOT,
    RESULTS,
    CLUSTER,
    WORKER,
    WORKERS,
    IMAGE,
    KUBECONFIG,
    apply,
    kube,
    run,
    save,
    owner,
    load_image,
)

NODE = "kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5"
CHART_URL = (
    "https://raw.githubusercontent.com/apache/pinot/release-1.6.0/helm/pinot-1.0.0.tgz"
)
CHART_SHA = "2d262e0d298cdc3969f2cb3aa82de1d932740b47f62e539922af98b76c717656"


def images():
    config = json.loads((ROOT / "config/images.json").read_text())
    arch = run(
        ["docker", "version", "--format", "{{.Server.Arch}}"], capture_output=True
    ).stdout.strip()
    return {
        name: value["repository"] + "@" + value["platforms"][arch]
        for name, value in config.items()
    }


def build():
    run([sys.executable, "scripts/prepare.py"])
    fingerprint = hashlib.sha256(
        (ROOT / ".build/source.sha256").read_bytes()
    ).hexdigest()
    receipt = RESULTS / "workload-image.json"
    old = json.loads(receipt.read_text()) if receipt.exists() else {}
    actual = run(
        ["docker", "image", "inspect", IMAGE, "--format", "{{.Id}}"],
        capture_output=True,
        check=False,
    )
    if (
        old.get("source_sha256") == fingerprint
        and actual.returncode == 0
        and old.get("image_id") == actual.stdout.strip()
    ):
        return
    run(["docker", "build", "--tag", IMAGE, ".build/delivery-workload"])
    source = run(
        [
            "docker",
            "run",
            "--pull",
            "never",
            "--rm",
            "--network",
            "none",
            IMAGE,
            "source",
        ],
        capture_output=True,
    ).stdout
    paths = [
        *sorted((ROOT / ".build/delivery-workload").glob("*.go")),
        ROOT / ".build/delivery-workload/go.mod",
        ROOT / ".build/delivery-workload/go.sum",
    ]
    expected = "".join(
        hashlib.sha256(path.read_bytes()).hexdigest() + "  " + path.name + "\n"
        for path in paths
    )
    if source != expected:
        raise RuntimeError("Built workload source differs from checkout")
    image_id = run(
        ["docker", "image", "inspect", IMAGE, "--format", "{{.Id}}"],
        capture_output=True,
    ).stdout.strip()
    receipt.write_text(
        json.dumps(
            {
                "source_sha256": fingerprint,
                "image_id": image_id,
                "native_build_checks": "go vet, go test, go build",
                "source_manifest": source,
            },
            indent=2,
        )
        + "\n"
    )


def kind_up():
    from tools import prepare

    prepare()
    build()
    run(["docker", "pull", NODE])
    free = (
        int(
            run(
                [
                    "docker",
                    "run",
                    "--rm",
                    "--network",
                    "none",
                    "--entrypoint",
                    "df",
                    NODE,
                    "-Pk",
                    "/var",
                ],
                capture_output=True,
            )
            .stdout.splitlines()[1]
            .split()[3]
        )
        * 1024
    )
    existing = run(["kind", "get", "clusters"], capture_output=True).stdout.splitlines()
    if CLUSTER not in existing and free < 20 * 1024**3:
        raise RuntimeError(
            "At least 20 GiB free Docker disk required before three-worker image imports; no source input or cluster creation started"
        )
    if CLUSTER not in existing:
        if (RESULTS / "cluster-owner.json").exists():
            raise RuntimeError("Receipted cluster absent; inspect before recreation")
        config = {
            "kind": "Cluster",
            "apiVersion": "kind.x-k8s.io/v1alpha4",
            "nodes": [
                {"role": "control-plane"},
                *[
                    {
                        "role": "worker",
                        "extraMounts": [
                            {"hostPath": str(RESULTS), "containerPath": "/journal"}
                        ],
                    }
                    for _ in WORKERS
                ],
            ],
        }
        (ROOT / ".build/kind-config.json").write_text(json.dumps(config))
        run(
            [
                "kind",
                "create",
                "cluster",
                "--name",
                CLUSTER,
                "--image",
                NODE,
                "--kubeconfig",
                str(KUBECONFIG),
                "--config",
                ".build/kind-config.json",
                "--wait",
                "180s",
            ]
        )
        names = run(
            ["kind", "get", "nodes", "--name", CLUSTER], capture_output=True
        ).stdout.splitlines()
        save(
            "cluster-owner.json",
            {
                name: json.loads(
                    run(["docker", "inspect", name], capture_output=True).stdout
                )[0]["Id"]
                for name in names
            },
        )
    owner()
    for name, image in images().items():
        run(["docker", "pull", image])
        load_image(image, WORKERS if name == "pinot" else [WORKER])
    load_image(IMAGE, [WORKER])


def dependencies():
    native = images()
    labels = {"app": "kafka"}
    env = {
        "CLUSTER_ID": "PV6cf7BlQ5y3pIKlNZLbdQ",
        "KAFKA_NODE_ID": "1",
        "KAFKA_PROCESS_ROLES": "broker,controller",
        "KAFKA_CONTROLLER_LISTENER_NAMES": "CONTROLLER",
        "KAFKA_LISTENER_SECURITY_PROTOCOL_MAP": "PLAINTEXT:PLAINTEXT,CONTROLLER:PLAINTEXT",
        "KAFKA_LISTENERS": "PLAINTEXT://:9092,CONTROLLER://:9093",
        "KAFKA_ADVERTISED_LISTENERS": "PLAINTEXT://kafka:9092",
        "KAFKA_INTER_BROKER_LISTENER_NAME": "PLAINTEXT",
        "KAFKA_CONTROLLER_QUORUM_VOTERS": "1@kafka:9093",
        "KAFKA_OFFSETS_TOPIC_REPLICATION_FACTOR": "1",
        "KAFKA_TRANSACTION_STATE_LOG_REPLICATION_FACTOR": "1",
        "KAFKA_TRANSACTION_STATE_LOG_MIN_ISR": "1",
        "KAFKA_LOG_DIRS": "/var/lib/kafka/data",
        "KAFKA_HEAP_OPTS": "-Xms128m -Xmx384m",
    }
    service = {
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": {"name": "kafka", "namespace": "pinot-lab"},
        "spec": {
            "selector": labels,
            "publishNotReadyAddresses": True,
            "ports": [
                {"name": "broker", "port": 9092},
                {"name": "controller", "port": 9093},
            ],
        },
    }
    stateful = {
        "apiVersion": "apps/v1",
        "kind": "StatefulSet",
        "metadata": {"name": "kafka", "namespace": "pinot-lab"},
        "spec": {
            "serviceName": "kafka",
            "replicas": 1,
            "selector": {"matchLabels": labels},
            "template": {
                "metadata": {"labels": labels},
                "spec": {
                    "nodeSelector": {"kubernetes.io/hostname": WORKER},
                    "securityContext": {"fsGroup": 1000},
                    "containers": [
                        {
                            "name": "kafka",
                            "image": native["kafka"],
                            "imagePullPolicy": "Never",
                            "env": [{"name": k, "value": v} for k, v in env.items()],
                            "resources": {
                                "requests": {"cpu": "100m", "memory": "256Mi"},
                                "limits": {"cpu": "1", "memory": "1Gi"},
                            },
                            "ports": [{"containerPort": 9092}, {"containerPort": 9093}],
                            "volumeMounts": [
                                {"name": "data", "mountPath": "/var/lib/kafka/data"}
                            ],
                            "readinessProbe": {
                                "tcpSocket": {"port": 9092},
                                "periodSeconds": 2,
                                "failureThreshold": 60,
                            },
                            "startupProbe": {
                                "tcpSocket": {"port": 9092},
                                "periodSeconds": 2,
                                "failureThreshold": 120,
                            },
                        }
                    ],
                },
            },
            "volumeClaimTemplates": [
                {
                    "metadata": {"name": "data"},
                    "spec": {
                        "accessModes": ["ReadWriteOnce"],
                        "resources": {"requests": {"storage": "2Gi"}},
                    },
                }
            ],
        },
    }
    apply({"apiVersion": "v1", "kind": "List", "items": [service, stateful]})
    kube("rollout", "status", "statefulset/kafka", "--timeout=240s")


def up():
    owner()
    apply({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "pinot-lab"}})
    apply(
        {
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {"name": "delivery-config", "namespace": "pinot-lab"},
            "data": {
                name: (ROOT / "deploy" / name).read_text()
                for name in ["schema.json", "table.json"]
            },
        }
    )
    dependencies()
    chart = ROOT / ".build/pinot-1.0.0.tgz"
    if not chart.exists():
        run(["curl", "-fsSL", CHART_URL, "--output", str(chart)])
    if hashlib.sha256(chart.read_bytes()).hexdigest() != CHART_SHA:
        raise RuntimeError("Released Helm chart digest mismatch")
    values = json.loads((ROOT / "deploy/values.json").read_text())
    native = images()
    for name, key in [("pinot", "image"), ("zookeeper", "zookeeper")]:
        image = values["image"] if key == "image" else values["zookeeper"]["image"]
        image["tag"] += "@" + native[name].split("@", 1)[1]
    (ROOT / ".build/values.json").write_text(json.dumps(values))
    run(
        [
            *shlex.split(os.environ["HELM"]),
            "upgrade",
            "--install",
            "pinot",
            str(chart),
            "--values",
            ".build/values.json",
            "--wait",
            "--timeout",
            "10m",
        ]
    )
    for name in ["controller", "broker"]:
        apply(
            {
                "apiVersion": "v1",
                "kind": "Service",
                "metadata": {"name": name, "namespace": "pinot-lab"},
                "spec": {
                    "type": "ExternalName",
                    "externalName": f"pinot-{name}.pinot-lab.svc.cluster.local",
                },
            }
        )
    pods = json.loads(
        kube(
            "get", "pods", "-l", "component=server", "-o", "json", capture_output=True
        ).stdout
    )["items"]
    if len(pods) != 3 or {p["spec"]["nodeName"] for p in pods} != set(WORKERS):
        raise RuntimeError(
            "Expected three Pinot servers on three distinct owned workers"
        )
    save(
        f"deployment-{time.time_ns()}.json",
        {"servers": pods, "chart_sha256": CHART_SHA, "runtime_images": native},
    )
