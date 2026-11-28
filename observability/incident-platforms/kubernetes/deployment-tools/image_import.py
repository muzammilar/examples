"""Preserve registry index digests when Docker exports only the native platform."""

import hashlib
import io
import json
from pathlib import Path
import re
import subprocess
import tarfile

from lab import ROOT, DOCKER, run, save


def anonymous_docker():
    anonymous = ROOT / ".build/anonymous-docker"
    anonymous.mkdir(parents=True, exist_ok=True)
    plugins = json.loads(
        run([*DOCKER, "info", "--format", "{{json .ClientInfo.Plugins}}"]).stdout
    )
    plugin = next(p for p in plugins if p["Name"] == "buildx")
    directory = str(Path(plugin["Path"]).resolve(strict=True).parent)
    (anonymous / "config.json").write_text(
        json.dumps({"cliPluginsExtraDirs": [directory]}) + "\n"
    )
    return [DOCKER[0], "--config", str(anonymous), *DOCKER[1:]]


def register_index(image, node_name, architecture):
    if "@sha256:" not in image:
        return
    digest = image.rsplit("@", 1)[1]
    if not re.fullmatch("sha256:[0-9a-f]{64}", digest):
        raise RuntimeError("Expected a pinned registry image")
    raw = subprocess.check_output(
        [
            *anonymous_docker(),
            "buildx",
            "imagetools",
            "inspect",
            image,
            "--raw",
        ],
        timeout=90,
    )
    if hashlib.sha256(raw).hexdigest() != digest[7:]:
        raw = raw.rstrip(b"\n")
    if hashlib.sha256(raw).hexdigest() != digest[7:]:
        raise RuntimeError("Registry manifest bytes differ from pinned digest")
    manifest = json.loads(raw)
    repository = image.rsplit("@", 1)[0]
    if ":" in repository.rsplit("/", 1)[-1]:
        repository = repository.rsplit(":", 1)[0]
    reference = repository + "@" + digest
    # A standard OCI layout may reference native-platform blobs that the earlier
    # Docker archive already installed in this node's content store. Keep the
    # original registry index, rather than relabel a child as its parent's digest.
    descriptor = {
        "mediaType": manifest["mediaType"],
        "digest": digest,
        "size": len(raw),
        "annotations": {
            "io.containerd.image.name": reference,
            "org.opencontainers.image.ref.name": reference,
        },
    }
    files = {
        "oci-layout": json.dumps({"imageLayoutVersion": "1.0.0"}).encode(),
        "index.json": json.dumps(
            {"schemaVersion": 2, "manifests": [descriptor]}
        ).encode(),
        "blobs/sha256/" + digest[7:]: raw,
    }
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w") as archive:
        for name, body in files.items():
            entry = tarfile.TarInfo(name)
            entry.size = len(body)
            archive.addfile(entry, io.BytesIO(body))
    imported = subprocess.run(
        [
            *DOCKER,
            "exec",
            "-i",
            node_name,
            "ctr",
            "--namespace",
            "k8s.io",
            "images",
            "import",
            "--platform",
            "linux/" + architecture,
            "--no-unpack",
            "--digests",
            "-",
        ],
        input=buffer.getvalue(),
        capture_output=True,
    )
    if imported.returncode:
        raise RuntimeError(
            "Pinned registry-index registration failed: "
            + imported.stderr.decode()[-2000:]
        )
    names = run(
        [
            *DOCKER,
            "exec",
            node_name,
            "ctr",
            "--namespace",
            "k8s.io",
            "images",
            "ls",
            "--quiet",
        ]
    ).stdout.splitlines()
    aliases = []
    for name in names:
        if name.startswith("import-") and "/" not in name:
            canonical = "docker.io/library/" + name
            if canonical not in names:
                run(
                    [
                        *DOCKER,
                        "exec",
                        node_name,
                        "ctr",
                        "--namespace",
                        "k8s.io",
                        "images",
                        "tag",
                        name,
                        canonical,
                    ]
                )
                aliases.append(canonical)
    save(
        ROOT / "results/image-indexes" / (digest[7:] + ".json"),
        {
            "source": image,
            "registered": reference,
            "digest": digest,
            "platform": "linux/" + architecture,
            "registry_bytes_verified": True,
            "canonical_import_aliases": aliases,
        },
    )
