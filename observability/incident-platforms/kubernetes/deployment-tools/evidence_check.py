"""Source-bound pure evidence checker; no cluster access or publication."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import shutil
import uuid

SOURCES = (
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "src/main.rs",
    "src/resources.rs",
    "src/evidence.rs",
    "src/kind_identity.rs",
    "src/phases.rs",
    "src/bootstrap.rs",
    "src/bootstrap_command.rs",
    "src/signoz_bootstrap.rs",
)


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in (path, *path.parents)):
        raise RuntimeError("Expected regular unlinked evidence tooling: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity(root):
    link = root / "report-tool"
    if not link.is_symlink() or link.readlink() != Path(
        "../deployment-tools/case-report"
    ):
        raise RuntimeError("Unexpected tracked case reporter link")
    source = root.parent / "deployment-tools/case-report"
    source_sha = hashlib.sha256(
        "".join(digest(source / name) for name in SOURCES).encode()
    ).hexdigest()
    binary = root / ".build/case-report/debug/incident-kubernetes-case-report"
    return binary, source_sha, digest(binary)


def preflight(root):
    before = identity(root)
    actual = subprocess.check_output(
        [str(before[0]), "--source-sha256"], text=True, timeout=15, env={}
    ).strip()
    if actual != before[1] or identity(root) != before:
        raise RuntimeError("Evidence checker is stale; run make build-evidence")
    return before


def check(root, mode, **request):
    before = preflight(root)
    response = subprocess.run(
        [str(before[0]), "--evidence"],
        cwd=root,
        text=True,
        input=json.dumps({"mode": mode, **request}),
        capture_output=True,
        timeout=120,
        env={},
    )
    if response.returncode:
        raise RuntimeError(
            response.stderr.strip() or "Native evidence validation failed"
        )
    if identity(root) != before:
        raise RuntimeError("Evidence checker changed during validation")
    return json.loads(response.stdout)


def private_context(root, configuration, context, ports=None):
    # Send bindings, endpoint and credential presence. Keep certificate bytes
    # and unknown option values out of the native request, including on errors.
    views = {}
    for group, field, public in (
        ("contexts", "context", {"cluster", "user"}),
        ("clusters", "cluster", {"server"}),
        ("users", "user", set()),
    ):
        rows = configuration.get(group) if isinstance(configuration, dict) else None
        views[group] = None
        if not isinstance(rows, list):
            continue
        projected = []
        for row in rows:
            item = row.get(field) if isinstance(row, dict) else None
            name = row.get("name") if isinstance(row, dict) else None
            projected.append(
                {
                    "name": name if isinstance(name, str) else None,
                    field: (
                        {
                            key: (
                                value
                                if key in public and isinstance(value, str)
                                else isinstance(value, str) and bool(value)
                            )
                            for key, value in item.items()
                        }
                        if isinstance(item, dict)
                        else None
                    ),
                }
            )
        views[group] = projected
    check(root, "private-context", configuration=views, context=context, ports=ports)


def launch_bootstrap(root, system):
    """Run one fixed platform bootstrap after private certificate/owner admission."""
    if system not in {"clickstack", "signoz"} or root.name != system:
        raise RuntimeError("Unexpected native bootstrap platform")
    selected = os.environ.get("INCIDENT_LAB_DIR")
    if selected is None or Path(selected).resolve(strict=True) != root:
        raise RuntimeError("INCIDENT_LAB_DIR differs from the bootstrap checkout")
    before = preflight(root)
    # Importing lab resolves the owned local Docker endpoint. Do that only after
    # the native build gate, then retain the established node/context guard.
    from lab import ROOT as lab_root, KUBECTL, node, run

    if lab_root != root:
        raise RuntimeError("Imported lab differs from the bootstrap checkout")

    config_sha = digest(root / "results/kubeconfig")
    # kind's private client-certificate identity needs no credential plugin,
    # auth-provider or ambient user/cloud configuration.
    configuration = json.loads(
        run([*KUBECTL, "config", "view", "--raw", "--output=json"]).stdout
    )
    private_context(root, configuration, "kind-" + system + "-incident")
    node()
    if digest(root / "results/kubeconfig") != config_sha:
        raise RuntimeError("Private kubeconfig changed during ownership validation")
    kubectl = shutil.which("kubectl")
    if kubectl is None:
        raise RuntimeError("kubectl is required for native bootstrap")
    result = subprocess.run(
        [str(before[0]), "--" + system + "-bootstrap"],
        cwd=root,
        input=json.dumps(
            {
                "kubectl": kubectl,
                "attempt": uuid.uuid4().hex,
                "kubeconfig_sha256": config_sha,
                **({"helm": shutil.which("helm")} if system == "signoz" else {}),
            }
        ),
        text=True,
        capture_output=True,
        timeout=650 if system == "signoz" else 600,
        env={},
    )
    if identity(root) != before:
        raise RuntimeError("Native bootstrap tooling changed during execution")
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Native bootstrap failed")
    return json.loads(result.stdout)
