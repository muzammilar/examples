"""Owned kind deployment lifecycle."""

import json
import sys
import time
from pods import (
    ROOT,
    RESULTS,
    CLUSTER,
    NODE,
    IMAGE,
    WORKER,
    SECOND,
    KUBECONFIG,
    run,
    kube,
    save,
    apply,
    owner,
    workload,
    verify_all,
    load_image,
    backend_image,
    source_digest,
)


def kind_up():
    from tools import prepare

    prepare()
    run([sys.executable, "scripts/prepare.py"])
    run(["docker", "build", "--tag", IMAGE, ".build/kv-workload"])
    existing = run(["kind", "get", "clusters"], capture_output=True).stdout.splitlines()
    if CLUSTER not in existing:
        if (RESULTS / "cluster-owner.json").exists():
            raise RuntimeError("Missing receipted cluster; inspect before recreating")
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
                    for _ in range(2)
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
    backend = backend_image()
    run(["docker", "pull", backend])
    load_image(backend, [WORKER])
    load_image(IMAGE, [WORKER, SECOND])


def up():
    owner()
    apply(
        {"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "slatedb-lab"}}
    )
    config = {
        name: (ROOT / "deploy" / name).read_text() for name in ["s3.json", "filer.toml"]
    }
    apply(
        {
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {"name": "object-config", "namespace": "slatedb-lab"},
            "data": config,
        }
    )
    backend = json.loads((ROOT / "deploy/backend.json").read_text())
    backend["items"][1]["spec"]["template"]["spec"]["containers"][0][
        "image"
    ] = backend_image()
    apply(backend)
    kube("rollout", "status", "statefulset/object-store", "--timeout=240s")
    statements = [
        "fs.configure -locationPrefix=/buckets/slatedb-lab -replication=000 -fsync=true -volumeGrowthCount=1 -apply"
    ]
    inventory = kube(
        "exec",
        "-i",
        "object-store-0",
        "--",
        "weed",
        "shell",
        "-master=object-store:9333",
        "-filer=object-store:8888",
        input="s3.bucket.list\n",
        capture_output=True,
    ).stdout
    if not any(line.split()[:1] == ["slatedb-lab"] for line in inventory.splitlines()):
        statements.append("s3.bucket.create -name=slatedb-lab -owner=slatedb-lab")
    for statement in statements:
        kube(
            "exec",
            "-i",
            "object-store-0",
            "--",
            "weed",
            "shell",
            "-master=object-store:9333",
            "-filer=object-store:8888",
            input=statement + "\n",
        )
    if (RESULTS / "control-case").exists():
        verify_all()
    else:
        prerequisite = workload("init", "1", "1024", "1")
        print(workload("contract", prerequisite))
        name = workload("init", "10000", "1024", "128")
        workload("writer", name, "a")
        (RESULTS / "control-case").write_text(name)
        verify_all()


def main():
    action = sys.argv[1]
    if action == "kind-up":
        kind_up()
    elif action == "up":
        up()
    elif action in ("test", "down"):
        owner()
        verify_all()
        if action == "down":
            proof = source_digest()
            kube("delete", "namespace", "slatedb-lab", "--wait=true", "--timeout=180s")
            (RESULTS / "verified-down").write_text(proof)
    elif action == "kind-down":
        owner()
        if not (RESULTS / "verified-down").exists():
            raise RuntimeError("Run verified down before deleting kind")
        if (RESULTS / "verified-down").read_text() != source_digest():
            raise RuntimeError("Source witnesses changed after verification")
        mounts = {
            m["Name"]
            for node in json.loads((RESULTS / "cluster-owner.json").read_text())
            for m in json.loads(
                run(["docker", "inspect", node], capture_output=True).stdout
            )[0]["Mounts"]
            if m["Type"] == "volume"
        }
        run(
            [
                "kind",
                "delete",
                "cluster",
                "--name",
                CLUSTER,
                "--kubeconfig",
                str(KUBECONFIG),
            ]
        )
        remaining = set(
            run(
                ["docker", "volume", "ls", "--format", "{{.Name}}"], capture_output=True
            ).stdout.splitlines()
        )
        if mounts & remaining:
            raise RuntimeError("Owned node volumes remain")
        KUBECONFIG.unlink(missing_ok=True)
        retired = RESULTS / "retired" / str(time.time_ns())
        retired.mkdir(parents=True)
        for name in ("cases", "cluster-owner.json", "control-case", "verified-down"):
            (RESULTS / name).rename(retired / name)
        save(
            "cleanup-" + retired.name + ".json",
            {
                "passed": True,
                "cluster": CLUSTER,
                "node_volumes_removed": sorted(mounts),
                "private_kubeconfig_removed": True,
            },
        )
    elif action in ("benchmark", "failover", "backend-restart"):
        from scenarios import execute

        execute(action)
    elif action == "reconcile-pre-input":
        from scenarios import reconcile_pre_input

        reconcile_pre_input()
    elif action == "status":
        owner()
        kube("get", "pods,pvc", "-o", "wide")
    else:
        raise ValueError(f"Scenario {action} not yet implemented; not a passing test")


if __name__ == "__main__":
    lock = RESULTS / "controller-lock"
    lock.mkdir()
    try:
        main()
    finally:
        lock.rmdir()
