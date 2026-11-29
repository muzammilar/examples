"""Resume this lab's verified teardown without adopting replacement resources."""

import hashlib
import json
import os
from pathlib import Path
import tempfile
import uuid

from pods import CLUSTER, KUBECONFIG, RESULTS, kube, owner, run

INTENT = "teardown-intent.json"
DELETE_INTENT = "cluster-delete-intent.json"
ARCHIVE_ENTRIES = ("cases", "control-case", "cluster-owner.json", "verified-down")


def sync_directory(path):
    descriptor = os.open(path, os.O_RDONLY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def publish(path, value):
    """Publish an immutable, fsynced receipt; never overwrite a collision."""
    if path.exists():
        if json.loads(path.read_text()) != value:
            raise RuntimeError(f"Receipt collision: {path}")
        return
    with tempfile.NamedTemporaryFile(
        dir=path.parent, prefix=".teardown-", delete=False
    ) as file:
        temporary = Path(file.name)
        try:
            file.write((json.dumps(value, indent=2) + "\n").encode())
            file.flush()
            os.fsync(file.fileno())
            os.link(temporary, path)
            sync_directory(path.parent)
        finally:
            temporary.unlink(missing_ok=True)


def archive_path(receipt):
    token = receipt["token"]
    if str(uuid.UUID(token)) != token or receipt["cluster"] != CLUSTER:
        raise RuntimeError("Invalid teardown identity")
    path = RESULTS / "retired" / token
    if receipt["archive"] != str(path):
        raise RuntimeError("Archive differs from the reserved destination")
    marker = {
        "token": token,
        "cluster": CLUSTER,
        "source_proof": receipt["source_proof"],
    }
    if json.loads((path / "archive-owner.json").read_text()) != marker:
        raise RuntimeError("Archive ownership differs")
    return path


def source_proof(receipt):
    archive = archive_path(receipt)
    active, retired = RESULTS / "cases", archive / "cases"
    if active.exists() == retired.exists():
        raise RuntimeError("Expected exactly one active or archived source corpus")
    cases = active if active.exists() else retired
    digest = hashlib.sha256()
    for path in sorted(cases.glob("*/*")):
        if path.name not in ("fixture.json", "producer.jsonl", "case-status.json"):
            continue
        digest.update(str(Path("cases") / path.relative_to(cases)).encode())
        with path.open("rb") as file:
            for block in iter(lambda: file.read(1024 * 1024), b""):
                digest.update(block)
    if digest.hexdigest() != receipt["source_proof"]:
        raise RuntimeError("Source histories changed after final verification")


def remaining_nodes(receipt, allow_missing):
    rows = run(
        ["docker", "ps", "--all", "--no-trunc", "--format", "{{json .}}"],
        capture_output=True,
    ).stdout
    present = {}
    for line in rows.splitlines():
        row = json.loads(line)
        name = row["Names"]
        labels = dict(
            part.split("=", 1)
            for part in row.get("Labels", "").split(",")
            if "=" in part
        )
        if name in receipt["nodes"]:
            if (
                row["ID"] != receipt["nodes"][name]
                or labels.get("io.x-k8s.kind.cluster") != CLUSTER
            ):
                raise RuntimeError(f"Owned node was replaced or relabeled: {name}")
            present[name] = row["ID"]
        elif labels.get("io.x-k8s.kind.cluster") == CLUSTER:
            raise RuntimeError(f"Unknown member of the owned cluster: {name}")
    if not allow_missing and present != receipt["nodes"]:
        raise RuntimeError("Owned nodes disappeared before cluster deletion began")
    return present


def namespace_uid():
    body = kube(
        "get",
        "namespace",
        "pinot-lab",
        "--ignore-not-found",
        "-o",
        "json",
        capture_output=True,
    ).stdout.strip()
    return json.loads(body)["metadata"]["uid"] if body else None


def down():
    path = RESULTS / INTENT
    if not path.exists():
        from scenarios import verify_all

        owner()
        proof = verify_all()
        nodes = json.loads((RESULTS / "cluster-owner.json").read_text())
        volumes = {}
        for name in nodes:
            state = json.loads(
                run(["docker", "inspect", name], capture_output=True).stdout
            )[0]
            if state["Id"] != nodes[name]:
                raise RuntimeError("Node changed during teardown preparation")
            for mount in state["Mounts"]:
                if mount["Type"] == "volume":
                    name = mount["Name"]
                    volumes[name] = json.loads(
                        run(
                            ["docker", "volume", "inspect", name], capture_output=True
                        ).stdout
                    )[0]
        uid = namespace_uid()
        if uid is None:
            raise RuntimeError(
                "Cannot initiate verified teardown without its namespace"
            )
        token = str(uuid.uuid4())
        archive = RESULTS / "retired" / token
        archive.mkdir(parents=True, exist_ok=False)
        receipt = {
            "token": token,
            "cluster": CLUSTER,
            "nodes": nodes,
            "volumes": volumes,
            "namespace_uid": uid,
            "source_proof": proof,
            "archive": str(archive),
        }
        publish(
            archive / "archive-owner.json",
            {"token": token, "cluster": CLUSTER, "source_proof": proof},
        )
        sync_directory(archive.parent)
        publish(path, receipt)
    receipt = json.loads(path.read_text())
    source_proof(receipt)
    remaining_nodes(receipt, allow_missing=False)
    uid = namespace_uid()
    if uid is not None:
        if uid != receipt["namespace_uid"]:
            raise RuntimeError("Namespace was replaced after verified teardown began")
        # The pinned chart has only namespaced resources. Namespace GC removes
        # the release, its Helm metadata and our Kafka/PVCs under one UID fence.
        options = {
            "apiVersion": "v1",
            "kind": "DeleteOptions",
            "preconditions": {"uid": receipt["namespace_uid"]},
        }
        kube(
            "delete",
            "--raw",
            "/api/v1/namespaces/pinot-lab",
            "-f",
            "-",
            input=json.dumps(options),
        )
        kube("wait", "--for=delete", "namespace/pinot-lab", "--timeout=180s")
        if namespace_uid() is not None:
            raise RuntimeError("Owned namespace still exists")
    publish(
        RESULTS / "verified-down",
        {"source_proof": receipt["source_proof"], "token": receipt["token"]},
    )


def archive_entry(archive, name):
    source, destination = RESULTS / name, archive / name
    if source.exists() and destination.exists():
        raise RuntimeError(f"Archive collision: {name}")
    if source.exists():
        source.rename(destination)
        sync_directory(RESULTS)
        sync_directory(archive)
    elif not destination.exists():
        raise RuntimeError(f"Missing teardown evidence: {name}")


def kind_down():
    receipt = json.loads((RESULTS / INTENT).read_text())
    archive = archive_path(receipt)
    source_proof(receipt)
    verified = RESULTS / "verified-down"
    if not verified.exists():
        verified = archive / "verified-down"
    if json.loads(verified.read_text()) != {
        "source_proof": receipt["source_proof"],
        "token": receipt["token"],
    }:
        raise RuntimeError("Missing matching verified namespace teardown")
    delete = RESULTS / DELETE_INTENT
    archived_delete = archive / DELETE_INTENT
    if delete.exists():
        if json.loads(delete.read_text()) != receipt:
            raise RuntimeError("Cluster deletion intent differs")
    elif archived_delete.exists():
        if json.loads(archived_delete.read_text()) != receipt:
            raise RuntimeError("Archived cluster deletion intent differs")
    else:
        remaining_nodes(receipt, allow_missing=False)
        if namespace_uid() is not None:
            raise RuntimeError("Namespace exists after verified teardown")
        publish(delete, receipt)
    present = remaining_nodes(receipt, allow_missing=True)
    if present:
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
    if remaining_nodes(receipt, allow_missing=True):
        raise RuntimeError("Owned nodes remain after cluster deletion")
    volumes = set(
        run(
            ["docker", "volume", "ls", "--format", "{{.Name}}"], capture_output=True
        ).stdout.splitlines()
    )
    for name in receipt["volumes"].keys() & volumes:
        actual = json.loads(
            run(["docker", "volume", "inspect", name], capture_output=True).stdout
        )[0]
        if actual != receipt["volumes"][name]:
            raise RuntimeError(f"Owned volume was replaced: {name}")
        holders = run(
            ["docker", "ps", "--all", "--filter", "volume=" + name, "--quiet"],
            capture_output=True,
        ).stdout.strip()
        if holders:
            raise RuntimeError(f"Another container holds an owned volume: {name}")
        run(["docker", "volume", "rm", name])
    KUBECONFIG.unlink(missing_ok=True)
    sync_directory(RESULTS)
    for name in ARCHIVE_ENTRIES:
        archive_entry(archive, name)
    source_proof(receipt)
    publish(archive / INTENT, receipt)
    publish(archive / DELETE_INTENT, receipt)
    publish(
        RESULTS / f"cleanup-{receipt['token']}.json",
        {
            "passed": True,
            "cluster": CLUSTER,
            "removed_node_volumes": sorted(receipt["volumes"]),
            "private_kubeconfig_removed": True,
            "archive": str(archive),
            "source_proof": receipt["source_proof"],
        },
    )


def prepare_next_cluster():
    """Retire completed phase receipts only when a new lifecycle is requested."""
    path = RESULTS / INTENT
    if not path.exists():
        return
    receipt = json.loads(path.read_text())
    if not (RESULTS / f"cleanup-{receipt['token']}.json").exists():
        raise RuntimeError(
            "Finish pending down/kind-down before starting another cluster"
        )
    kind_down()
    (RESULTS / DELETE_INTENT).unlink(missing_ok=True)
    path.unlink()
    sync_directory(RESULTS)
