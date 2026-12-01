"""Source-bound launch of this lab's native Grafana/ClickStack/SigNoz bootstrap."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import uuid

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "scripts/platform-bootstrap"
BINARY = ROOT / ".build/platform-bootstrap/debug/incident-platform-bootstrap"
INPUTS = (
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "src/main.rs",
    "src/workflow.rs",
    "src/docker.rs",
    "src/tempo.rs",
    "src/clickstack.rs",
    "src/signoz.rs",
)
SOURCE_LINKS = {
    "admission-history.go": "../../three-signal-incident/incident-workload/history.go",
    "corpus.go": "../../three-signal-incident/incident-workload/corpus.go",
    "logs_reader.go": "../../three-signal-incident/incident-workload/logs_reader.go",
    "metrics_reader.go": "../../three-signal-incident/incident-workload/metrics_reader.go",
    "storage-observer.go": "../../greptime-victoria/telemetry-workload/disk.go",
    "traces_reader.go": "../../three-signal-incident/incident-workload/traces_reader.go",
}


def digest(path):
    if not path.is_file() or any(part.is_symlink() for part in (path, *path.parents)):
        raise RuntimeError("Missing or linked platform bootstrap input: " + str(path))
    with path.open("rb") as stream:
        value = hashlib.sha256()
        for block in iter(lambda: stream.read(65536), b""):
            value.update(block)
        return value.hexdigest()


def identity():
    combined = "".join(digest(SOURCE / name) for name in INPUTS)
    return hashlib.sha256(combined.encode()).hexdigest(), digest(BINARY)


def preflight():
    before = identity()
    actual = subprocess.check_output(
        [BINARY, "--source-sha256"], text=True, timeout=10, env={}
    ).strip()
    if actual != before[0] or identity() != before:
        raise RuntimeError(
            "Platform bootstrap is stale; run make build-platform-bootstrap"
        )
    return before


def tempo_routing(request, pin):
    if identity() != pin:
        raise RuntimeError("Grafana evidence tool changed during Tempo lookup")
    result = subprocess.run(
        [BINARY, "tempo-routing"],
        cwd=ROOT,
        env={},
        text=True,
        input=json.dumps(request, allow_nan=False),
        capture_output=True,
        timeout=30,
    )
    if result.returncode:
        raise RuntimeError(
            result.stderr.strip() or "Native Tempo evidence check failed"
        )
    if identity() != pin:
        raise RuntimeError("Grafana evidence tool changed during Tempo lookup")
    return json.loads(result.stdout)


def sources():
    link = ROOT / "incident-workload"
    source = ROOT.parent / "incident-workload"
    if (
        not link.is_symlink()
        or link.readlink() != Path("../incident-workload")
        or link.resolve() != source
    ):
        raise RuntimeError("Unexpected platform workload source link")
    files = {p.name: p for p in source.glob("*.go")}
    files.update({name: source / name for name in ("go.mod", "go.sum")})
    result = {}
    for name, path in sorted(files.items()):
        if name in SOURCE_LINKS:
            relative = Path(SOURCE_LINKS[name])
            target = Path(os.path.normpath(source / relative))
            if not path.is_symlink() or path.readlink() != relative:
                raise RuntimeError("Unexpected tracked workload link: " + name)
            # Validate the declared target's ancestry before reading its bytes.
            result[name] = digest(target)
            if path.resolve() != target:
                raise RuntimeError("Workload link escaped its declared source")
        else:
            result[name] = digest(path)
    return result


def run(mode, *, platform="grafana"):
    if mode not in {"bootstrap", "active"}:
        raise ValueError(mode)
    if platform not in {"grafana", "clickstack", "signoz"} or (
        platform in {"clickstack", "signoz"} and mode != "bootstrap"
    ):
        raise ValueError("Unsupported native platform bootstrap")
    before = preflight()
    from control import ROOT as caller_root, ENDPOINT, PROJECT
    from ingress_mode import selected_mode

    ingress = selected_mode()
    expected_project = "obs-incident-platforms"
    if ingress == "persistent-queue":
        if platform not in {"clickstack", "signoz"}:
            raise RuntimeError("Unsupported bootstrap ingress mode")
        expected_project += "-" + platform + "-persistent-queue"
    if caller_root != ROOT or PROJECT != expected_project:
        raise RuntimeError("Unexpected native bootstrap checkout/project")
    docker = shutil.which("docker")
    if docker is None:
        raise RuntimeError("Docker CLI is required")
    manifest = sources() if mode == "bootstrap" else {}
    result = subprocess.run(
        [BINARY, platform + "-bootstrap" if platform != "grafana" else mode],
        cwd=ROOT,
        env={},
        text=True,
        input=json.dumps(
            {
                "endpoint": ENDPOINT,
                "project": PROJECT,
                "docker": docker,
                "uid": int(os.environ.get("LAB_UID", os.getuid())),
                "attempt": uuid.uuid4().hex,
                "sources": manifest,
                "ingress_mode": ingress,
            }
        ),
        capture_output=True,
    )
    if identity() != before or (mode == "bootstrap" and sources() != manifest):
        raise RuntimeError(
            "Platform controller/workload source changed during bootstrap"
        )
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Native platform bootstrap failed")
    value = json.loads(result.stdout)
    if mode == "bootstrap":
        print(value["evidence"])
    return value
