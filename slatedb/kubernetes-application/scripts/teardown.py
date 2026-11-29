"""Resume only previously verified, receipted namespace and kind destruction."""

import json
import os
from pathlib import Path
import tempfile
import time

from pods import (
    CLUSTER,
    CTX,
    KUBECONFIG,
    RESULTS,
    kube,
    owner,
    run,
    source_digest,
    verify_all,
)


def require_active_lifecycle(action):
    if action in ("down", "kind-down", "status", "report"):
        return
    if any(
        (RESULTS / name).exists()
        for name in ("teardown-intent.json", "destroy-intent.json", "verified-down")
    ):
        raise RuntimeError(
            "Finish pending down/kind-down before creating or verifying workload state"
        )


def load(path):
    return json.loads(path.read_text())


def persist(path, body):
    """Publish a complete, fsynced receipt without replacing an existing one."""
    if path.exists():
        if path.read_bytes() != body:
            raise RuntimeError(f"Existing teardown receipt differs: {path}")
        return
    descriptor, temporary = tempfile.mkstemp(prefix=".teardown-", dir=path.parent)
    try:
        with os.fdopen(descriptor, "wb") as file:
            file.write(body)
            file.flush()
            os.fsync(file.fileno())
        os.link(temporary, path)
        sync_directory(path.parent)
    finally:
        Path(temporary).unlink(missing_ok=True)


def sync_directory(path):
    descriptor = os.open(path, os.O_RDONLY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def persist_json(path, value):
    persist(path, (json.dumps(value, sort_keys=True, indent=2) + "\n").encode())


def validate(intent):
    if (
        intent["version"] != 1
        or intent["cluster"] != CLUSTER
        or intent["context"] != CTX
    ):
        raise RuntimeError("Teardown receipt belongs to another cluster/context")
    if intent["kubeconfig"] != str(KUBECONFIG):
        raise RuntimeError("Teardown receipt has another kubeconfig")


def namespace_uid():
    output = kube(
        "get",
        "namespace",
        "slatedb-lab",
        "--ignore-not-found=true",
        "-o",
        "json",
        capture_output=True,
    ).stdout.strip()
    return json.loads(output)["metadata"]["uid"] if output else None


def down():
    owner()
    path = RESULTS / "teardown-intent.json"
    if path.exists():
        intent = load(path)
        validate(intent)
        if load(RESULTS / "cluster-owner.json") != intent["nodes"]:
            raise RuntimeError("Node ownership changed after final verification")
        if source_digest() != intent["source_proof"]:
            raise RuntimeError("Source witnesses changed after final verification")
    else:
        before = source_digest()
        verify_all()
        if source_digest() != before:
            raise RuntimeError("Source witnesses changed during final verification")
        uid = namespace_uid()
        if not uid:
            raise RuntimeError("Namespace absent without a verified teardown intent")
        intent = {
            "version": 1,
            "cluster": CLUSTER,
            "context": CTX,
            "kubeconfig": str(KUBECONFIG),
            "nodes": load(RESULTS / "cluster-owner.json"),
            "source_proof": before,
            "namespace_uid": uid,
        }
        persist_json(path, intent)
    current = namespace_uid()
    if current and current != intent["namespace_uid"]:
        raise RuntimeError("Namespace was replaced after final verification")
    if current:
        # Pin deletion to the verified namespace, including across a get/delete race.
        kube(
            "delete",
            "--raw",
            "/api/v1/namespaces/slatedb-lab",
            "-f",
            "-",
            input=json.dumps(
                {
                    "apiVersion": "v1",
                    "kind": "DeleteOptions",
                    "preconditions": {"uid": intent["namespace_uid"]},
                }
            ),
        )
        kube("wait", "--for=delete", "namespace/slatedb-lab", "--timeout=180s")
    if namespace_uid() is not None:
        raise RuntimeError("Owned namespace remains after deletion")
    persist(RESULTS / "verified-down", intent["source_proof"].encode())


def remaining_nodes(expected):
    names = run(
        [
            "docker",
            "ps",
            "--all",
            "--filter",
            f"label=io.x-k8s.kind.cluster={CLUSTER}",
            "--format",
            "{{.Names}}",
        ],
        capture_output=True,
    ).stdout.splitlines()
    if not set(names).issubset(expected):
        raise RuntimeError("Unknown kind node found; refusing cluster deletion")
    remaining = {}
    for name, expected_id in expected.items():
        ids = run(
            [
                "docker",
                "ps",
                "--all",
                "--no-trunc",
                "--filter",
                f"name=^/{name}$",
                "--format",
                "{{.ID}}",
            ],
            capture_output=True,
        ).stdout.splitlines()
        if ids and (ids != [expected_id] or name not in names):
            raise RuntimeError(
                "Recorded node name was reused or lost its owned kind label"
            )
        if ids:
            remaining[name] = ids[0]
    if set(names) != set(remaining):
        raise RuntimeError("Owned node inventory changed during inspection")
    return remaining


def volume_identity(name):
    document = json.loads(
        run(["docker", "volume", "inspect", name], capture_output=True).stdout
    )
    if len(document) != 1 or document[0].get("Name") != name:
        raise RuntimeError("Unexpected owned volume inspection")
    info = document[0]
    if not info.get("CreatedAt") or not info.get("Driver"):
        raise RuntimeError("Owned volume lacks identity evidence")
    return {
        key: info.get(key)
        for key in ("Name", "CreatedAt", "Driver", "Scope", "Options", "Labels")
    }


def archive_directory(intent):
    name = intent["archive"]
    if not name.isdigit():
        raise RuntimeError("Invalid teardown archive name")
    return RESULTS / "retired" / name


def reserve_archive(intent):
    archive = archive_directory(intent)
    archive.parent.mkdir(parents=True, exist_ok=True)
    archive.mkdir(exist_ok=False)
    persist_json(archive / "archive-owner.json", intent)
    sync_directory(archive.parent)
    sync_directory(RESULTS)


def owned_archive(intent):
    archive = archive_directory(intent)
    marker = archive / "archive-owner.json"
    if archive.is_symlink() or not archive.is_dir() or not marker.is_file():
        raise RuntimeError("Missing owned archive reservation")
    if load(marker) != intent:
        raise RuntimeError("Archive ownership differs from destroy intent")
    return archive


def proof_for(intent):
    archive = owned_archive(intent)
    active, retired = RESULTS / "cases", archive / "cases"
    if active.exists() == retired.exists():
        raise RuntimeError("Expected exactly one source corpus during archival")
    return source_digest(active if active.exists() else retired)


def archived_cleanup():
    reports = sorted(RESULTS.glob("cleanup-*.json"))
    if not reports:
        raise RuntimeError("No active or completed destroy receipt")
    report = load(reports[-1])
    archive = report.get("archive")
    if not isinstance(archive, str) or not archive.isdigit():
        raise RuntimeError("Historical cleanup has no resumable destroy receipt")
    intent = load(RESULTS / "retired" / archive / "destroy-intent.json")
    validate(intent)
    if proof_for(intent) != intent["source_proof"]:
        raise RuntimeError("Archived source witnesses changed")
    if remaining_nodes(intent["nodes"]):
        raise RuntimeError("A completed cleanup unexpectedly has live owned nodes")
    existing = set(
        run(
            ["docker", "volume", "ls", "--format", "{{.Name}}"], capture_output=True
        ).stdout.splitlines()
    )
    if existing.intersection(intent["volumes"]):
        raise RuntimeError("A completed cleanup unexpectedly has retained node volumes")
    if KUBECONFIG.exists():
        raise RuntimeError("Private kubeconfig reappeared after completed cleanup")


def destroy():
    path = RESULTS / "destroy-intent.json"
    if path.exists():
        intent = load(path)
        validate(intent)
    elif not (RESULTS / "cluster-owner.json").exists():
        archived_cleanup()
        return
    else:
        owner()
        proof = source_digest()
        if (RESULTS / "verified-down").read_text() != proof:
            raise RuntimeError("Run verified down before deleting kind")
        if namespace_uid() is not None:
            raise RuntimeError("Namespace still exists after verified down")
        nodes = load(RESULTS / "cluster-owner.json")
        if remaining_nodes(nodes) != nodes:
            raise RuntimeError("Missing nodes before destroy intent was captured")
        volumes = {}
        for node in nodes:
            info = json.loads(
                run(["docker", "inspect", node], capture_output=True).stdout
            )
            if len(info) != 1 or info[0]["Id"] != nodes[node]:
                raise RuntimeError("Node identity changed during volume capture")
            for mount in info[0]["Mounts"]:
                if mount["Type"] == "volume":
                    volumes[mount["Name"]] = volume_identity(mount["Name"])
        if not volumes:
            raise RuntimeError("No owned kind volume identities captured")
        intent = {
            "version": 1,
            "cluster": CLUSTER,
            "context": CTX,
            "kubeconfig": str(KUBECONFIG),
            "nodes": nodes,
            "volumes": volumes,
            "source_proof": proof,
            "archive": str(time.time_ns()),
            "archive_members": [
                "cases",
                "cluster-owner.json",
                "control-case",
                "verified-down",
            ],
        }
        if (RESULTS / "teardown-intent.json").exists():
            intent["archive_members"].append("teardown-intent.json")
        reserve_archive(intent)
        persist_json(path, intent)
    if proof_for(intent) != intent["source_proof"]:
        raise RuntimeError("Source witnesses changed after verified teardown")
    if remaining_nodes(intent["nodes"]):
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
    if remaining_nodes(intent["nodes"]):
        raise RuntimeError("Owned kind nodes remain after deletion")
    existing = set(
        run(
            ["docker", "volume", "ls", "--format", "{{.Name}}"], capture_output=True
        ).stdout.splitlines()
    )
    for name in sorted(existing.intersection(intent["volumes"])):
        if volume_identity(name) != intent["volumes"][name]:
            raise RuntimeError("Owned volume name was reused after destroy intent")
        run(["docker", "volume", "rm", name])
    remaining = set(
        run(
            ["docker", "volume", "ls", "--format", "{{.Name}}"], capture_output=True
        ).stdout.splitlines()
    )
    if remaining.intersection(intent["volumes"]):
        raise RuntimeError("Owned node volumes remain")
    KUBECONFIG.unlink(missing_ok=True)
    archive = owned_archive(intent)
    for name in intent["archive_members"]:
        source, destination = RESULTS / name, archive / name
        if source.exists() and not destination.exists():
            source.rename(destination)
            sync_directory(RESULTS)
            sync_directory(archive)
        elif source.exists() or not destination.exists():
            raise RuntimeError(f"Ambiguous interrupted archive member: {name}")
    if proof_for(intent) != intent["source_proof"]:
        raise RuntimeError("Source witnesses changed during archival")
    report = {
        "passed": True,
        "cluster": CLUSTER,
        "archive": intent["archive"],
        "source_proof": intent["source_proof"],
        "node_volumes_removed": sorted(intent["volumes"]),
        "private_kubeconfig_removed": True,
    }
    persist_json(RESULTS / f"cleanup-{intent['archive']}.json", report)
    if (archive / path.name).exists():
        raise RuntimeError(
            "Destroy intent exists in both active and archived locations"
        )
    path.rename(archive / path.name)
    sync_directory(RESULTS)
    sync_directory(archive)
