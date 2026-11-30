"""Garage-specific fault control; independent SDK traffic and native audits."""

import hashlib
import json
import math
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import uuid
from contextlib import ExitStack
from itertools import pairwise
from pathlib import Path

import recovery_evidence
from witness import attempted_objects, records
from witness_archive import archive_oracles

ROOT = Path(__file__).resolve().parents[1]
CONTROLLER_SOURCE = Path(__file__).read_bytes()
BASE = Path(os.environ.get("RESULTS_DIR", "results/recovery")).resolve()
PROJECT = os.environ.get("COMPOSE_PROJECT_NAME", "garage-s3-cluster")
COMPOSE = ["docker", "compose", "--project-name", PROJECT]
SERVICES = {*[f"garage{i}" for i in range(9)], "s3"}
TARGETS = SERVICES
USER = f"{os.getuid()}:{os.getgid()}"
RUST_PROJECT_LABEL = "label=com.muzammilar.garage.s3-driver=rust"
RUST_DRIVER_LABEL_KEY = "com.muzammilar.garage.s3-driver"
RUST_TEST_RECEIPT = "rust-test.json"
RUST_TEST_REPORTS = ("cases-manifest.json", "correctness.json")
BOUND_ACTOR_IMAGES = {
    "rust-lifecycle-workload": "GARAGE_BOUND_RUST_IMAGE",
    "tools": "GARAGE_BOUND_TOOLS_IMAGE",
}
RUST_DISK_WITNESSES = (
    "rust-disk-intent.json",
    "case.json",
    "status.json",
    "result.json",
    "churn.jsonl",
    "reader.jsonl",
    "reconciliation.json",
    "churn-run.json",
    "writer.json",
    "reader.json",
)


def s3_driver():
    value = os.environ.get("S3_DRIVER", "python")
    if value not in {"python", "rust"}:
        raise RuntimeError("S3_DRIVER must be python or rust")
    return value


def driver_check():
    driver = s3_driver()
    if driver == "rust":
        if any(key in os.environ for key in BOUND_ACTOR_IMAGES.values()):
            raise RuntimeError("Set Rust actor images through the disk case only")
        if PROJECT != "garage-s3-cluster" or not os.environ.get(
            "DOCKER_HOST", ""
        ).startswith("unix:///"):
            raise RuntimeError(
                "Rust lifecycle requires the owned project and explicit Unix Docker socket"
            )
        if (
            os.environ.get("DOCKER_CONTEXT")
            or os.environ.get("COMPOSE_DISABLE_ENV_FILE") != "1"
        ):
            raise RuntimeError("Rust lifecycle requires isolated Compose configuration")
        if (
            Path(os.environ.get("DOCKER_CONFIG", "")).absolute()
            != ROOT / ".build/rust-docker-config"
            or os.environ.get("COMPOSE_FILE")
            != os.pathsep.join(
                str(ROOT / name)
                for name in ("docker-compose.yml", "docker-compose.rust.yml")
            )
        ):
            raise RuntimeError(
                "Rust lifecycle requires its private Docker config and owned Compose file"
            )
        if (
            os.environ.get("S3_ACCESS_KEY") != "GK0123456789abcdef01234567"
            or os.environ.get("S3_SECRET_KEY") != "local-only-object-storage-secret-key"
        ):
            raise RuntimeError("Rust lifecycle requires static lab-only credentials")
        if (
            os.environ.get("GARAGE_CONFIG_DIR", "config/generated")
            != "config/generated"
        ):
            raise RuntimeError("Rust lifecycle requires example-owned config/generated")
        relative = Path(os.environ.get("RESULTS_DIR", "results/recovery"))
        if (
            relative.is_absolute()
            or len(relative.parts) < 2
            or relative.parts[0] != "results"
            or ".." in relative.parts
        ):
            raise RuntimeError(
                "Rust results must stay inside the owned results directory"
            )
        for relative_path in [
            Path(".build"),
            Path("config"),
            Path("config/generated"),
            *[Path(*relative.parts[:n]) for n in range(1, len(relative.parts) + 1)],
        ]:
            if (ROOT / relative_path).is_symlink():
                raise RuntimeError(
                    "Rust lifecycle refuses symlinked owned configuration/results"
                )
        generated = ROOT / "config/generated"
        if generated.exists() and any(
            path.is_symlink() or not path.is_file() for path in generated.iterdir()
        ):
            raise RuntimeError(
                "Rust generated configuration must contain regular files"
            )
    fixture = BASE / "fixture.json"
    if (
        fixture.exists()
        and json.loads(fixture.read_text()).get("s3_driver", "python") != driver
    ):
        raise RuntimeError(
            "S3_DRIVER differs from the retained fixture; use its recorded driver"
        )


def python_project_check():
    if s3_driver() != "python" or PROJECT != "garage-s3-cluster":
        return
    project_label = "label=com.docker.compose.project=" + PROJECT
    for command in (("ps", "-aq"), ("volume", "ls", "-q"), ("network", "ls", "-q")):
        resources = run(
            ["docker", *command, "--filter", project_label, "--filter", RUST_PROJECT_LABEL]
        )
        if resources.strip():
            raise RuntimeError(
                "Rust owns the Garage project; use its original driver and results directory"
            )

    # Fixtures created before the Compose ownership labels still have an intent.
    # Their selected results path is independent of the caller's RESULTS_DIR.
    results = ROOT / "results"
    if results.is_symlink():
        raise RuntimeError("Refusing linked Garage results during project ownership check")
    daemon_id = None
    for path in results.rglob("rust-infrastructure-intent.json"):
        if path.is_symlink() or not path.is_file():
            continue
        intent = json.loads(path.read_text())
        if intent.get("root") != str(ROOT) or intent.get("project") != PROJECT:
            continue
        marker = path.parent / "teardown.json"
        teardown_intent = path.parent / "rust-teardown-intent.json"
        if all(p.is_file() and not p.is_symlink() for p in (marker, teardown_intent)):
            if json.loads(marker.read_text()) == {
                "fixture_id": intent["id"],
                "teardown_intent_sha256": hashlib.sha256(teardown_intent.read_bytes()).hexdigest(),
                "finished": True,
            }:
                continue
        if daemon_id is None:
            daemon_id = run(["docker", "info", "--format", "{{.ID}}"]).strip()
        if intent["daemon"]["id"] == daemon_id:
            raise RuntimeError("Unfinished Rust Garage fixture at " + str(path.parent))


def run(args, *, env=None, timeout=900, **kwargs):
    try:
        result = subprocess.run(
            args,
            check=True,
            text=True,
            capture_output=True,
            env=env,
            timeout=timeout,
            **kwargs,
        )
    except subprocess.CalledProcessError as error:
        print(error.stdout or "", end="", flush=True)
        print(error.stderr or "", end="", file=sys.stderr, flush=True)
        raise
    if result.stderr:
        print(result.stderr, end="", flush=True)
    return result.stdout


def compose(*args, **kwargs):
    return run(COMPOSE + list(args), **kwargs)


def env_for(directory):
    return os.environ | {
        "COMPOSE_PROJECT_NAME": PROJECT,
        "RESULTS_DIR": os.path.relpath(directory, ROOT),
        "DURATION": os.environ.get("FAULT_DURATION", "900"),
    }


def save(path, value):
    with path.with_suffix(".tmp").open("w") as stream:
        json.dump(value, stream, indent=2)
        stream.write("\n")
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(path.with_suffix(".tmp"), path)


def tools_image():
    suffix = "rust-audit" if s3_driver() == "rust" else "tools"
    return f"{PROJECT}-{suffix}:dev"


def image_id(tag):
    (image,) = json.loads(run(["docker", "image", "inspect", tag]))
    digest = image["Id"]
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise RuntimeError("Docker did not resolve an immutable image ID: " + tag)
    return digest


def rust_disk_image(target, running_image):
    configured = json.loads(compose("config", "--format", "json"))
    reference = configured["services"][target]["image"]
    resolved = image_id(reference)
    if resolved != running_image:
        raise RuntimeError(f"Rust replacement image differs from running {target}: {reference}")
    return resolved


def start_fault_target(target, rust_image=None):
    options = ["up", "-d", "--no-deps", "--wait", "--wait-timeout", "120"]
    if rust_image is None:
        compose(*options, target, timeout=180)
    else:
        compose(
            *options, "--no-build", "--pull", "never", target,
            env=os.environ | {"GARAGE_IMAGE": rust_image}, timeout=180,
        )


def rust_disk_actors():
    writer = image_id(f"{PROJECT}-rust-lifecycle-workload:dev")
    # Detect an older cached driver before creating a disk case or starting traffic.
    probe = subprocess.run(
        ["docker", "run", "--rm", "--pull", "never", "--network", "none",
         "--entrypoint", "/app/s3-workload", writer, "--help"],
        capture_output=True, text=True, timeout=30, check=False,
    )
    if probe.returncode != 1:
        raise RuntimeError(
            f"Rust actor capability probe exited {probe.returncode}: "
            + probe.stderr.strip()
        )
    usage = probe.stderr.strip().removeprefix("use ").split("|")
    if "churn-writer" not in usage:
        raise RuntimeError(
            "Rust workload image lacks churn-writer; run make build with S3_DRIVER=rust"
        )
    return {
        "writer": {
            "service": "rust-lifecycle-workload",
            "image": writer,
            "entrypoint": "/app/s3-workload",
            "args": ["churn-writer"],
        },
        "reader": {
            "service": "tools",
            "image": image_id(tools_image()),
            "entrypoint": "python",
            "args": ["/app/traffic.py", "reader"],
        },
    }


def rust_fault_duration():
    value = os.environ.get("FAULT_DURATION", "900")
    if re.fullmatch(r"[0-9]{1,4}", value):
        seconds = int(value)
        if 60 <= seconds <= 1800:
            return seconds
    raise RuntimeError("Rust FAULT_DURATION must be an integer from 60 to 1800 seconds")


def fault_actor(case, name, role, case_info):
    command = COMPOSE + ["run", "--rm", "-T", "--name", name, "--user", USER]
    env = env_for(case)
    if case_info.get("s3_driver") != "rust":
        command += ["--entrypoint", "python", "tools", "/app/traffic.py", role]
    else:
        actor = case_info["actors"][role]
        service = actor["service"]
        env["DURATION"] = str(case_info["fault_duration_seconds"])
        env[BOUND_ACTOR_IMAGES[service]] = actor["image"]
        command += [
            "--no-deps", "--pull", "never", "--entrypoint", actor["entrypoint"],
            service, *actor["args"],
        ]
    return command, env


def witness_digest(path):
    if path.is_symlink() or not path.is_file():
        raise RuntimeError("Missing or linked Rust witness: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def rust_disk_witnesses(case):
    return {name: witness_digest(case / name) for name in RUST_DISK_WITNESSES}


def rust_reader_complete(case, requests):
    path = case / "reader.json"
    if path.is_symlink() or not path.is_file():
        raise RuntimeError("Missing or linked Rust reader completion: " + str(path))
    receipt = json.loads(path.read_text())
    count = receipt.get("requests")
    if (
        receipt.get("stopped_by_controller") is not True
        or type(count) is not int
        or count != requests
        or count < 1
    ):
        raise RuntimeError("Rust reader did not complete the bound disk case: " + str(path))


def completed_rust_disks(fixture):
    roster = fixture.get("rust_disk_cases", {})
    if not isinstance(roster, dict):
        raise RuntimeError("Invalid Rust disk completion roster")
    missing = set(roster)
    witnessed = {}
    for case in sorted(BASE.glob("fault-disk-*")):
        if case.is_symlink() or not case.is_dir():
            raise RuntimeError("Unexpected Rust disk case path: " + str(case))
        if case.name not in roster:
            raise RuntimeError("Interrupted Rust disk case; preserve " + str(case))
        receipt = case / "rust-disk-complete.json"
        receipt_digest = witness_digest(receipt)
        if roster[case.name] != receipt_digest:
            raise RuntimeError("Rust disk completion receipt changed: " + str(receipt))
        value = json.loads(receipt.read_text())
        hashes = rust_disk_witnesses(case)
        if set(value.get("files", {})) != set(hashes):
            raise RuntimeError("Invalid Rust disk witness roster: " + str(receipt))
        for name, digest in hashes.items():
            if value["files"][name] != digest:
                raise RuntimeError("Rust disk witness changed: " + str(case / name))
        intent = json.loads((case / "rust-disk-intent.json").read_text())
        if intent["fixture_id"] != fixture["id"] or intent["case_sha256"] != hashes["case.json"]:
            raise RuntimeError("Rust disk actor binding changed: " + str(case))
        if json.loads((case / "status.json").read_text()).get("passed") is not True:
            raise RuntimeError("Rust disk case remains failed: " + str(case))
        missing.remove(case.name)
        witnessed.update({f"{case.name}/{name}": digest for name, digest in hashes.items()})
        witnessed[f"{case.name}/{receipt.name}"] = receipt_digest
    if missing:
        raise RuntimeError("Recorded Rust disk case missing: " + ", ".join(sorted(missing)))
    return witnessed


def tool(directory, *args, entrypoint=None, timeout=900):
    options = ["run", "--rm", "-T", "--user", USER]
    if entrypoint:
        options += ["--entrypoint", entrypoint]
    service = "tools"
    if s3_driver() == "rust" and entrypoint is None:
        if not args or args[0] not in {
            "create",
            "seed",
            "test",
            "probe",
            "drop",
            "verify-healthy",
            "verify",
            "archive",
            "confirm-absent",
        }:
            raise RuntimeError("Rust lifecycle does not support this workload action")
        service = "rust-lifecycle-workload"
    output = compose(*options, service, *args, env=env_for(directory), timeout=timeout)
    print(output, end="", flush=True)
    return output


def inventory():
    ids = compose("ps", "-aq").split()
    if not ids:
        raise RuntimeError("no owned infrastructure")
    containers = json.loads(run(["docker", "inspect", *ids]))
    found = {}
    for container in containers:
        labels = container["Config"]["Labels"]
        name = labels["com.docker.compose.service"]
        if name not in SERVICES:
            continue
        if labels["com.docker.compose.project"] != PROJECT or name in found:
            raise RuntimeError("foreign or duplicate service: " + name)
        found[name] = container
    if set(found) != SERVICES:
        raise RuntimeError("incomplete infrastructure inventory")
    return found


def rust_resources(containers=None):
    current = inventory() if containers is None else containers
    for value in current.values():
        labels = value["Config"]["Labels"]
        if (
            Path(labels.get("com.docker.compose.project.working_dir", "")).resolve()
            != ROOT
        ):
            raise RuntimeError("Rust resource belongs to another checkout")
    label = "label=com.docker.compose.project=" + PROJECT
    ids = run(["docker", "ps", "-aq", "--no-trunc", "--filter", label]).split()
    expected_ids = sorted(c["Id"] for c in current.values())
    if sorted(ids) != expected_ids:
        raise RuntimeError("Unreceipted same-project container")
    disks = volumes(current)
    names = run(["docker", "volume", "ls", "-q", "--filter", label]).split()
    if set(names) != set(disks):
        raise RuntimeError("Unreceipted same-project volume")
    networks = run(
        ["docker", "network", "ls", "--no-trunc", "-q", "--filter", label]
    ).split()
    named = run(
        [
            "docker",
            "network",
            "ls",
            "--no-trunc",
            "-q",
            "--filter",
            "name=^" + PROJECT + "_default$",
        ]
    ).split()
    if len(networks) != 1 or networks != named:
        raise RuntimeError("Unreceipted or ambiguous project network")
    return {
        "containers": expected_ids,
        "volumes": disks,
        "networks": networks,
        "daemon": rust_daemon(),
    }


def rust_daemon():
    identifier = run(["docker", "info", "--format", "{{.ID}}"]).strip()
    if not identifier:
        raise RuntimeError("Missing Docker daemon identity")
    return {"endpoint": os.environ["DOCKER_HOST"], "id": identifier}


def rust_project_empty(resources=None):
    label = "label=com.docker.compose.project=" + PROJECT
    queries = [
        ["docker", "ps", "-aq", "--filter", label],
        ["docker", "ps", "-aq", "--filter", "name=^/" + PROJECT + "[-_]"],
        ["docker", "volume", "ls", "-q", "--filter", label],
        ["docker", "volume", "ls", "-q", "--filter", "name=^" + PROJECT + "_"],
        ["docker", "network", "ls", "-q", "--filter", label],
        ["docker", "network", "ls", "-q", "--filter", "name=^" + PROJECT + "_"],
    ]
    for query in queries:
        if run(query).strip():
            return False
    if resources is not None:
        for key, args in (
            ("containers", ["ps", "-aq", "--no-trunc"]),
            ("volumes", ["volume", "ls", "-q"]),
            ("networks", ["network", "ls", "--no-trunc", "-q"]),
        ):
            if set(resources[key]) & set(run(["docker", *args]).split()):
                return False
    return True


def rust_creation_check(*, retire=False):
    fixture_path = BASE / "fixture.json"
    if (BASE / "teardown.json").exists():
        if not retire:
            raise RuntimeError("Run Rust docker-up to start a new fixture")
        rust_retire_completed()
    if fixture_path.exists():
        fixture = json.loads(fixture_path.read_text())
        if (
            fixture.get("s3_driver") != "rust"
            or fixture.get("rust_resources") != rust_resources()
        ):
            raise RuntimeError(
                "Rust infrastructure does not match its retained fixture"
            )
        completed_rust_disks(fixture)
        return False
    if not rust_project_empty():
        raise RuntimeError("Rust creation refuses unreceipted project resources")
    if (ROOT / "config/generated").exists():
        raise RuntimeError("Rust creation refuses existing generated configuration")
    if any(BASE.iterdir()):
        raise RuntimeError(
            "Rust creation refuses unreceipted results; preserve and diagnose them"
        )
    seal_json(
        BASE / "rust-infrastructure-intent.json",
        {
            "id": str(uuid.uuid4()),
            "project": PROJECT,
            "s3_driver": "rust",
            "root": str(ROOT),
            "daemon": rust_daemon(),
        },
    )
    return True


def record_rust_infrastructure():
    fixture_path = BASE / "fixture.json"
    intent = json.loads((BASE / "rust-infrastructure-intent.json").read_text())
    resources = rust_resources()
    if (
        intent.get("root") != str(ROOT)
        or intent.get("project") != PROJECT
        or intent.get("s3_driver") != "rust"
        or intent.get("daemon") != resources["daemon"]
    ):
        raise RuntimeError("Rust infrastructure intent belongs to another fixture")
    seal_json(
        fixture_path,
        intent | {"stage": "infrastructure", "rust_resources": resources},
    )


def rust_files(fixture):
    names = {
        "fixture.json",
        "manifest.json",
        "seed.json",
        "reconciliation.json",
        "physical-baseline.json",
        "physical-recovery.json",
        "native-ring.json",
    }
    for optional in (
        *RUST_TEST_REPORTS, "fault-history.json", RUST_TEST_RECEIPT,
    ):
        path = BASE / optional
        if path.exists() or path.is_symlink():
            names.add(optional)
    if RUST_TEST_RECEIPT in names:
        rust_test_stage(fixture["id"])
    history = BASE / "publication-history"
    if not history.is_dir() or history.is_symlink():
        raise RuntimeError("Missing real Rust publication history")
    names.update(str(p.relative_to(BASE)) for p in history.iterdir())
    hashes = completed_rust_disks(fixture)
    for name in sorted(names):
        hashes[name] = witness_digest(BASE / name)
    return hashes


def rust_binding(resources=None):
    fixture = json.loads((BASE / "fixture.json").read_text())
    if resources is None:
        resources = rust_resources()
    if (
        fixture.get("s3_driver") != "rust"
        or fixture.get("stage") != "ready"
        or fixture.get("rust_resources") != resources
    ):
        raise RuntimeError("Rust fixture resource identity changed or is unreceipted")
    return {
        "fixture_id": fixture["id"],
        "s3_driver": "rust",
        "project": PROJECT,
        "root": str(ROOT),
        "resources": resources,
        "files": rust_files(fixture),
    }


def seal_json(path, value):
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as stream:
        temporary = Path(stream.name)
        try:
            json.dump(value, stream, indent=2)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
            os.link(temporary, path)
        finally:
            temporary.unlink()
    sync_directory(path.parent)


def sync_directory(path):
    descriptor = os.open(path, os.O_RDONLY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def rust_receipt_paths():
    fixture = json.loads((BASE / "fixture.json").read_text())
    token = str(uuid.UUID(fixture["id"]))
    return BASE / ("rust-drop-" + token + ".json"), BASE / (
        "rust-cleanup-" + token + ".json"
    )


def validate_rust_cleanup(resources=None):
    intent_path, receipt_path = rust_receipt_paths()
    if (
        not intent_path.is_file()
        or not receipt_path.is_file()
        or intent_path.is_symlink()
        or receipt_path.is_symlink()
    ):
        raise RuntimeError(
            "Rust fixture needs successful make down and its bound cleanup receipt"
        )
    intent, receipt = json.loads(intent_path.read_text()), json.loads(
        receipt_path.read_text()
    )
    cleanup_path = BASE / "cleanup.json"
    if (
        cleanup_path.is_symlink()
        or not cleanup_path.is_file()
        or intent != (rust_binding() if resources is None else rust_binding(resources))
        or receipt.get("intent_sha256")
        != hashlib.sha256(intent_path.read_bytes()).hexdigest()
        or receipt.get("cleanup_sha256")
        != hashlib.sha256(cleanup_path.read_bytes()).hexdigest()
        or receipt.get("bucket_absent") is not True
    ):
        raise RuntimeError("Rust cleanup receipt is stale or changed")
    if json.loads(cleanup_path.read_text()).get("bucket_deleted") is not True:
        raise RuntimeError("Rust bucket cleanup did not complete")
    return intent, receipt


def prepare_rust_drop():
    intent_path, receipt_path = rust_receipt_paths()
    if intent_path.exists():
        validate_rust_cleanup()
        confirm_rust_absence()
        return
    fixture_check()
    history()
    verify(BASE)
    seal_json(intent_path, rust_binding())


def confirm_rust_absence():
    result = json.loads(tool(BASE, "confirm-absent"))
    if result != {"bucket_absent": True}:
        raise RuntimeError("Rust did not independently confirm bucket absence")


def record_rust_cleanup():
    intent_path, receipt_path = rust_receipt_paths()
    if (
        intent_path.is_symlink()
        or not intent_path.is_file()
        or json.loads(intent_path.read_text()) != rust_binding()
    ):
        raise RuntimeError("Rust drop lacks an unchanged pre-drop intent")
    cleanup_path = BASE / "cleanup.json"
    if (
        cleanup_path.is_symlink()
        or not cleanup_path.is_file()
        or json.loads(cleanup_path.read_text()).get("bucket_deleted") is not True
    ):
        raise RuntimeError("Rust bucket cleanup did not complete")
    confirm_rust_absence()
    receipt = {
        "intent_sha256": hashlib.sha256(intent_path.read_bytes()).hexdigest(),
        "cleanup_sha256": hashlib.sha256(cleanup_path.read_bytes()).hexdigest(),
        "bucket_absent": True,
    }
    if receipt_path.exists():
        if receipt_path.is_symlink() or json.loads(receipt_path.read_text()) != receipt:
            raise RuntimeError("Prior Rust cleanup receipt differs; preserving it")
    else:
        seal_json(receipt_path, receipt)


def identity(container):
    return {key: container[key] for key in ["Id", "RestartCount"]} | {
        "StartedAt": container["State"]["StartedAt"],
        "Pid": container["State"]["Pid"],
    }


def check_survivors(before, after, target):
    for name in SERVICES - {target}:
        if (
            identity(before[name]) != identity(after[name])
            or not after[name]["State"]["Running"]
        ):
            raise RuntimeError("survivor restarted or stopped: " + name)


def volumes(containers):
    names = sorted(
        {
            m["Name"]
            for c in containers.values()
            for m in c["Mounts"]
            if m["Type"] == "volume"
        }
    )
    values = json.loads(run(["docker", "volume", "inspect", *names]))
    if any(
        (v.get("Labels") or {}).get("com.docker.compose.project") != PROJECT
        for v in values
    ):
        raise RuntimeError("foreign volume")
    return {v["Name"]: v["CreatedAt"] for v in values}


def mounted_volume(container, destination):
    mounts = [
        m["Name"] for m in container["Mounts"]
        if m["Type"] == "volume" and m["Destination"] == destination
    ]
    if len(mounts) != 1:
        raise RuntimeError("Expected one owned volume at " + destination)
    return mounts[0]


def rust_disk_preflight():
    intent, _ = rust_receipt_paths()
    if intent.exists() or intent.is_symlink():
        raise RuntimeError("Rust cleanup already started; refusing disk replacement")
    generated = ROOT / "config/generated"
    config = sorted(generated.glob("garage*.toml"))
    marker = generated / "runtime-config.sha256"
    digest = hashlib.sha256(b"".join(path.read_bytes() for path in config)).hexdigest()
    if len(config) != 9 or not marker.is_file() or marker.read_text().strip() != digest:
        raise RuntimeError("Rust disk replacement requires the prepared runtime configuration")


def rust_disk_intent(case, before, target):
    fixture = json.loads((BASE / "fixture.json").read_text())
    resources = rust_resources(before)
    if fixture.get("rust_resources") != resources:
        raise RuntimeError("Rust disk target is outside the recorded fixture")
    container = before[target]
    if container["Config"]["Labels"].get(RUST_DRIVER_LABEL_KEY) != "rust":
        raise RuntimeError("Rust disk replacement requires the Rust ownership label")
    intent = {
        "fixture_id": fixture["id"],
        "fixture_sha256": witness_digest(BASE / "fixture.json"),
        "target": target,
        "case_sha256": witness_digest(case / "case.json"),
        "data": mounted_volume(container, "/data"),
        "metadata": mounted_volume(container, "/meta"),
        "resources": resources,
    }
    if intent["data"] == intent["metadata"]:
        raise RuntimeError("Rust disk target's data and metadata volumes overlap")
    seal_json(case / "rust-disk-intent.json", intent)
    return intent


def rust_disk_transition(intent, before, after):
    target = intent["target"]
    check_survivors(before, after, target)
    new = after[target]
    old = before[target]
    if (
        new["Id"] == old["Id"]
        or new["Image"] != old["Image"]
        or new["Config"]["Labels"].get(RUST_DRIVER_LABEL_KEY) != "rust"
        or mounted_volume(new, "/data") != intent["data"]
        or mounted_volume(new, "/meta") != intent["metadata"]
    ):
        raise RuntimeError("Rust replacement changed the bound target identity or mount mapping")
    prior, current = intent["resources"], rust_resources(after)
    expected_ids = sorted((set(prior["containers"]) - {old["Id"]}) | {new["Id"]})
    data = intent["data"]
    if (
        current["containers"] != expected_ids
        or current["networks"] != prior["networks"]
        or current["daemon"] != prior["daemon"]
        or set(current["volumes"]) != set(prior["volumes"])
        or {
            name
            for name in prior["volumes"]
            if prior["volumes"][name] != current["volumes"][name]
        } != {data}
    ):
        raise RuntimeError("Rust disk replacement changed unrelated fixture resources")
    require_rust_disk(data, current["volumes"][data])
    return current


def fixture_check(*, allow_initializing=False):
    driver_check()
    value = json.loads((BASE / "fixture.json").read_text())
    current = inventory()
    if value.get("stage") != "ready" and not (
        allow_initializing and value.get("stage") == "initializing"
    ):
        raise RuntimeError(
            "interrupted bootstrap requires diagnosis; no seed or oracle is overwritten"
        )
    if s3_driver() == "rust":
        completed_rust_disks(value)
        if value.get("rust_resources") != rust_resources(current):
            raise RuntimeError("Rust fixture resource identity changed or is unreceipted")
    if value["project"] != PROJECT or value["volumes"] != volumes(current):
        raise RuntimeError(
            "fixture storage changed; preserve evidence and diagnose before proceeding"
        )
    if any(
        not c["State"]["Running"]
        or c["State"].get("Health", {}).get("Status") != "healthy"
        for c in current.values()
    ):
        raise RuntimeError("fixture has stopped members")
    return current


def history():
    values = []
    seen = set()
    for case in sorted(BASE.glob("fault-*")):
        if not case.is_dir():
            continue
        for value in attempted_objects(
            records(case / "churn.jsonl")
        ) + attempted_objects(records(case / "multipart.jsonl")):
            key = value["object"]["key"]
            if key in seen:
                raise RuntimeError("repeated object across histories: " + key)
            seen.add(key)
            values.append(value)
    save(BASE / "fault-history.json", values)
    return values


def api(node, endpoint, payload=None):
    return json.loads(
        compose(
            "exec",
            "-e",
            "RUST_LOG=warn",
            "-T",
            node,
            "/garage",
            "json-api",
            endpoint,
            json.dumps(payload),
            timeout=30,
        )
    )


def healthy(directory, processes=None):
    deadline = time.monotonic() + 120
    while True:
        if processes:
            live(processes)
        values = {f"garage{i}": api(f"garage{i}", "GetClusterHealth") for i in range(9)}
        save(directory / "native-health.json", values)
        if recovery_evidence.check("health", values=values):
            return
        if time.monotonic() > deadline:
            raise RuntimeError("native membership/quorum did not recover")
        time.sleep(1)


def metadata_idle(stats, workers, include_block_errors=True):
    return recovery_evidence.check(
        "idle", stats=stats, workers=workers, include_block_errors=include_block_errors
    )


def queues(directory, processes=None, include_block_errors=True):
    deadline = time.monotonic() + 1200
    peers = json.loads((BASE / "fixture.json").read_text())["peers"]
    while True:
        if processes:
            live(processes)
        value = api("garage0", "GetNodeStatistics", {"node": "*", "body": None})
        save(directory / "native-statistics.json", value)
        workers = api("garage0", "ListWorkers", {"node": "*", "body": {}})
        save(directory / "native-workers.json", workers)
        quiet = recovery_evidence.check(
            "metadata",
            peers=peers,
            stats=value,
            workers=workers,
            include_block_errors=include_block_errors,
        )
        if quiet:
            return
        if time.monotonic() > deadline:
            raise RuntimeError("native metadata queues/resync errors did not clear")
        time.sleep(2)


def refresh_metadata(directory, processes, number):
    live(processes)
    workers = api("garage0", "ListWorkers", {"node": "*", "body": {}})
    peers = json.loads((BASE / "fixture.json").read_text())["peers"]
    stats = api("garage0", "GetNodeStatistics", {"node": "*", "body": None})
    if not recovery_evidence.check(
        "metadata",
        peers=peers,
        stats=stats,
        workers=workers,
        include_block_errors=False,
    ):
        return False
    started = time.time()
    logs = []
    for i in range(9):
        live(processes)
        logs.append(
            compose(
                "exec",
                "-e",
                "RUST_LOG=warn",
                "-T",
                f"garage{i}",
                "/garage",
                "repair",
                "--yes",
                "tables",
                timeout=30,
            )
        )
    (directory / f"metadata-sweep-{number}.log").write_text("\n".join(logs))
    with (directory / "metadata-sweeps.jsonl").open("a") as stream:
        stream.write(
            json.dumps(
                {
                    "sweep": number,
                    "started_at": started,
                    "finished_at": time.time(),
                    "live_roles": sorted(processes),
                }
            )
            + "\n"
        )
        stream.flush()
        os.fsync(stream.fileno())
    print("NATIVE METADATA SWEEP", number, flush=True)
    return True


def native(directory, mode, processes=None, refresh_pending=False):
    source_sha, binary_sha = recovery_evidence.preflight()
    before = recovery_evidence.begin_audit(directory, mode)
    name = PROJECT + "-audit-" + uuid.uuid4().hex[:12]
    command = COMPOSE + [
        "run",
        "--rm",
        "-T",
        "--name",
        name,
        "--user",
        USER,
        "audit",
        mode,
    ]
    log_path = directory / f"native-{mode}-{uuid.uuid4().hex[:8]}.log"
    save(
        log_path.with_suffix(".request.json"),
        {
            "mode": mode,
            "container": name,
            "before": before,
            "checker_source_sha256": source_sha,
            "checker_binary_sha256": binary_sha,
        },
    )
    try:
        with log_path.open("w") as log:
            job = subprocess.Popen(
                command, env=env_for(directory), stdout=log, stderr=subprocess.STDOUT
            )
            deadline = time.monotonic() + 1300
            next_refresh = time.monotonic() + 30
            sweeps = 0
            try:
                while job.poll() is None:
                    if processes:
                        live(processes)
                    if refresh_pending and time.monotonic() >= next_refresh:
                        if sweeps >= 8:
                            raise RuntimeError(
                                "eight metadata recovery sweeps did not restore the live ACK prefix"
                            )
                        if refresh_metadata(directory, processes or {}, sweeps + 1):
                            sweeps += 1
                        next_refresh = time.monotonic() + 30
                    if time.monotonic() > deadline:
                        raise RuntimeError("native physical audit deadline exceeded")
                    time.sleep(0.25)
                if job.returncode:
                    print(log_path.read_text(), flush=True)
                    raise RuntimeError("native physical audit failed")
            finally:
                try:
                    if job.poll() is None:
                        run(["docker", "stop", "--time", "5", name], timeout=30)
                        job.wait(timeout=30)
                finally:
                    log.flush()
                    os.fsync(log.fileno())
        print(log_path.read_text(), end="", flush=True)
        after = recovery_evidence.finish_audit(directory, before)
        proof = recovery_evidence.placement(directory) if mode == "wait" else None
        if recovery_evidence.finish_audit(directory, before) != after:
            raise RuntimeError("Native audit output changed during host validation")
        save(
            log_path.with_suffix(".verified.json"),
            {"mode": mode, "after": after, "placement": proof},
        )
    except BaseException as error:
        try:
            save(
                log_path.with_suffix(".failure.json"),
                {"mode": mode, "error": str(error)},
            )
        except Exception as evidence_error:
            error.add_note("Could not preserve audit failure: " + str(evidence_error))
        raise


def require_rust_disk(volume, created_at):
    info = json.loads(run(["docker", "volume", "inspect", volume]))[0]
    labels = info.get("Labels") or {}
    if (
        info["Name"] != volume
        or info["CreatedAt"] != created_at
        or labels.get("com.docker.compose.project") != PROJECT
        or labels.get(RUST_DRIVER_LABEL_KEY) != "rust"
    ):
        raise RuntimeError("Volume differs from the Rust disk receipt: " + volume)
    return info


def prepare_disk(directory, target, rust_intent=None):
    volume = mounted_volume(target, "/meta")
    if rust_intent:
        if volume != rust_intent["metadata"]:
            raise RuntimeError("Rust metadata disk differs from the replacement intent")
        info = require_rust_disk(volume, rust_intent["resources"]["volumes"][volume])
        case = (directory / "case.json").read_bytes()
        if hashlib.sha256(case).hexdigest() != rust_intent["case_sha256"]:
            raise RuntimeError("Rust disk actor binding changed: " + str(directory))
        helper_image = json.loads(case)["tools_image"]
        pull_options = ["--pull", "never"]
    else:
        info = json.loads(run(["docker", "volume", "inspect", volume]))[0]
        if info["Labels"]["com.docker.compose.project"] != PROJECT:
            raise RuntimeError("refusing foreign metadata disk")
        helper_image = tools_image()
        pull_options = []
    save(directory / "retained-meta.json", info)
    # Native documented marker recovery; keep the metadata DB and node identity.
    run(
        [
            "docker",
            "run",
            "--rm",
            *pull_options,
            "--network",
            "none",
            "-v",
            volume + ":/meta",
            "--entrypoint",
            "python",
            helper_image,
            "-c",
            "from pathlib import Path; Path('/meta/data_layout').unlink()",
        ],
        timeout=30,
    )


def repair(directory, processes=None):
    # Container readiness is not native peer convergence. A full-sync launch
    # must see the repaired member, then metadata must precede block repair.
    healthy(directory, processes)
    queues(directory, processes, include_block_errors=False)
    outputs = []
    started = time.time()
    repair_id = uuid.uuid4().hex[:12]
    for i in range(9):
        if processes:
            live(processes)
        outputs.append(
            compose(
                "exec",
                "-e",
                "RUST_LOG=warn",
                "-T",
                f"garage{i}",
                "/garage",
                "repair",
                "--yes",
                "tables",
                timeout=30,
            )
        )
    queues(directory, processes, include_block_errors=False)
    for i in range(9):
        if processes:
            live(processes)
        outputs.append(
            compose(
                "exec",
                "-e",
                "RUST_LOG=warn",
                "-T",
                f"garage{i}",
                "/garage",
                "repair",
                "--yes",
                "blocks",
                timeout=30,
            )
        )
    (directory / f"repair-{repair_id}.log").write_text("\n".join(outputs))
    with (directory / "repairs.jsonl").open("a") as stream:
        stream.write(
            json.dumps(
                {
                    "id": repair_id,
                    "started_at": started,
                    "finished_at": time.time(),
                    "live_roles": sorted(processes or {}),
                }
            )
            + "\n"
        )
        stream.flush()
        os.fsync(stream.fileno())


def live_prefix(directory, processes):
    live(processes)
    prefix = directory / "live-repair-prefix"
    prefix.mkdir()
    for name in [
        "manifest",
        "cases-manifest",
        "benchmark-manifest",
        "benchmark-attempts",
        "fault-history",
        "fixture",
        "multipart-published",
    ]:
        path = directory / (name + ".json")
        if path.exists():
            shutil.copy2(path, prefix / path.name)
    data = (directory / "churn.jsonl").read_bytes()
    data = data[: data.rfind(b"\n") + 1]
    values = attempted_objects([json.loads(line) for line in data.splitlines()])
    if sum(v["acked"] for v in values) < 5:
        raise RuntimeError("no live ACK prefix to repair")
    with (prefix / "churn.jsonl").open("xb") as stream:
        stream.write(data)
        stream.flush()
        os.fsync(stream.fileno())
    save(
        prefix / "prefix.json",
        {"ack_objects": sum(v["acked"] for v in values), "captured_at": time.time()},
    )
    native(prefix, "snapshot", processes)
    live(processes)
    return prefix


def verify(directory, processes=None, *, refresh_pending=False):
    healthy(directory, processes)
    if s3_driver() == "rust":
        action = "verify" if (directory / "churn.jsonl").exists() else "verify-healthy"
        tool(directory, action)
    elif (directory / "churn.jsonl").exists():
        tool(directory, "verify")
    else:
        tool(
            directory,
            "-c",
            'import workload as w; w.save("reconciliation",w.Store().verify())',
            entrypoint="python",
        )
    healthy(directory, processes)
    native(directory, "snapshot", processes)
    native(directory, "wait", processes, refresh_pending=refresh_pending)
    queues(directory, processes)


def rust_test_stage(fixture_id):
    receipt = BASE / RUST_TEST_RECEIPT
    if receipt.is_symlink() or not receipt.is_file():
        raise RuntimeError("Expected a regular Rust API test receipt")
    previous = json.loads(receipt.read_text())
    started = {"fixture_id": fixture_id, "stage": "started"}
    if previous == started:
        return "started"
    if (
        isinstance(previous, dict)
        and previous.get("fixture_id") == fixture_id
        and previous.get("stage") == "passed"
    ):
        hashes = {name: witness_digest(BASE / name) for name in RUST_TEST_REPORTS}
        if previous == {"fixture_id": fixture_id, "stage": "passed", "files": hashes}:
            return "passed"
    raise RuntimeError("Rust API test receipt no longer matches its evidence")


def rust_test():
    fixture_check()
    intent, _ = rust_receipt_paths()
    if intent.exists() or intent.is_symlink():
        raise RuntimeError("Rust cleanup already started; refusing test")
    cases, correctness = (BASE / name for name in RUST_TEST_REPORTS)
    receipt = BASE / RUST_TEST_RECEIPT
    publications = BASE / "publication-history"
    if any(path.is_symlink() for path in (cases, correctness, receipt, publications)):
        raise RuntimeError("Rust API test evidence must not be linked")
    files = (cases, correctness)
    fixture = {"fixture_id": json.loads((BASE / "fixture.json").read_text())["id"]}
    incomplete = (
        "Rust API test did not complete. Preserve its journals and use make verify "
        "for retained readback."
    )
    if receipt.exists():
        if rust_test_stage(fixture["fixture_id"]) != "passed":
            raise RuntimeError(incomplete)
    elif any(path.exists() for path in files) or any(publications.glob("cases-*.jsonl")):
        # Historical reports lack a receipt. Reject evidence of a newer case
        # while retaining the read-only route for complete historical runs.
        if (
            not all(path.is_file() for path in files)
            or correctness.stat().st_mtime_ns < cases.stat().st_mtime_ns
        ):
            raise RuntimeError(incomplete)
    else:
        tool(BASE, "verify-healthy")
        tool(BASE, "/app/workload.py", "unit", entrypoint="python")
        seal_json(receipt, fixture | {"stage": "started"})
        tool(BASE, "test")
        history()
        verify(BASE)
        hashes = {name: witness_digest(BASE / name) for name in RUST_TEST_REPORTS}
        save(receipt, fixture | {"stage": "passed", "files": hashes})
        sync_directory(BASE)
        return
    history()
    verify(BASE)


def diagnostics(directory, containers, label):
    out = directory / ("server-logs-" + label)
    out.mkdir(exist_ok=True)
    for name, value in containers.items():
        with (out / (name + ".log")).open("w") as stream:
            subprocess.run(
                ["docker", "logs", "--timestamps", "--tail", "5000", value["Id"]],
                stdout=stream,
                stderr=subprocess.STDOUT,
                check=True,
                timeout=30,
            )


def phase(directory, name):
    path = directory / "phases.jsonl"
    with path.open("a") as stream:
        stream.write(json.dumps({"phase": name, "time": time.time()}) + "\n")
        stream.flush()
        os.fsync(stream.fileno())
    print("PHASE", name, flush=True)


def live(processes):
    for name, process in processes.items():
        if process.poll() is not None:
            raise RuntimeError(name + " exited before native recovery")


def progress(directory, processes, since, seconds=60):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        live(processes)
        counts = []
        for file, stage in [("churn.jsonl", "ack"), ("reader.jsonl", "get")]:
            path = directory / file
            data = path.read_bytes() if path.exists() else b""
            lines = data.split(b"\n")[:-1]
            counts.append(
                sum(
                    e["stage"] == stage and e["time"] >= since
                    for e in map(json.loads, lines)
                )
            )
        if min(counts) >= 5:
            return
        time.sleep(0.25)
    raise RuntimeError("no live read/write progress within bounded wait")


def distributions(events):
    result = {"count": len(events)}
    if not events:
        return result
    values = sorted(e["seconds"] * 1000 for e in events)
    result |= {
        f"p{p}_ms": values[math.ceil(len(values) * p / 100) - 1] for p in [50, 99]
    }
    result["max_ms"] = values[-1]
    return result


def report(directory):
    marks = records(directory / "phases.jsonl")
    reads = records(directory / "reader.jsonl")
    writes = [r for r in records(directory / "churn.jsonl") if r["stage"] != "attempt"]
    sections = {}
    for begin, end in pairwise(marks):
        duration = end["time"] - begin["time"]
        section = {"seconds": duration}
        for stage, events in [
            ("ack", writes),
            ("ambiguous", writes),
            ("get", reads),
            ("get_error", reads),
        ]:
            subset = [
                e
                for e in events
                if e["stage"] == stage and begin["time"] <= e["time"] < end["time"]
            ]
            section[stage] = distributions(subset) | {
                "ops_per_second": len(subset) / duration
            }
        sections[begin["phase"]] = section
    success_times = [marks[0]["time"]] + [
        r["time"] for r in reads if r["stage"] == "get"
    ]
    history_values = history()
    return {
        "phases": sections,
        "writer": {
            s: sum(r["stage"] == s for r in writes) for s in ["ack", "ambiguous"]
        },
        "reader": {
            s: sum(r["stage"] == s for r in reads)
            for s in ["get", "get_error", "wrong"]
        },
        "longest_read_completion_gap_seconds": max(
            b - a for a, b in pairwise(success_times)
        ),
        "cumulative_ack_objects": sum(v["acked"] for v in history_values),
        "histories": len([p for p in BASE.glob("fault-*") if p.is_dir()]),
    }


def data_target(copies, expected):
    owners = sorted({node for block in expected for node in copies.get(block, [])})
    if not owners or any(node not in range(9) for node in owners):
        raise RuntimeError("no known required-block owner")
    return f"garage{owners[0]}"


def fault(mode):
    rust = s3_driver() == "rust"
    if rust:
        if mode != "disk":
            raise RuntimeError("Rust fault parity is only staged for disk replacement")
        duration = rust_fault_duration()
    before = fixture_check()
    if rust:
        rust_disk_preflight()
    history()
    if rust:
        tool(BASE, "verify-healthy")
    native(BASE, "snapshot")
    native(BASE, "wait")
    copies = json.loads((BASE / "block-placement.json").read_text())
    expected = set(json.loads((BASE / "physical-baseline.json").read_text()))
    target_name = os.environ.get("FAULT_TARGET") or data_target(copies, expected)
    if target_name not in TARGETS or mode == "disk" and target_name == "s3":
        raise ValueError("target/mode is not allowlisted")
    free_bytes = json.loads((BASE / "physical-recovery.json").read_text())[
        "docker_data_free_bytes"
    ]
    if rust and free_bytes < 6 * 1024**3:
        raise RuntimeError("less than 6 GiB free in Docker; refusing fault injection")
    rust_image = rust_disk_image(target_name, before[target_name]["Image"]) if rust else None
    actors = rust_disk_actors() if rust else None
    case = (
        BASE
        / f"fault-{mode}-{target_name}-{time.strftime('%Y%m%dT%H%M%S')}-{uuid.uuid4().hex[:8]}"
    )
    case.mkdir()
    case_info = {
        "id": uuid.uuid4().hex,
        "mode": mode,
        "target": target_name,
        "controller_sha256": hashlib.sha256(CONTROLLER_SOURCE).hexdigest(),
        "tools_image": (
            actors["reader"]["image"] if rust else json.loads(
                run(["docker", "image", "inspect", tools_image()])
            )[0]["Id"]
        ),
    }
    source_sha, binary_sha = recovery_evidence.preflight()
    case_info["recovery_evidence"] = {
        "source_sha256": source_sha,
        "binary_sha256": binary_sha,
    }
    if rust:
        case_info.update(
            s3_driver="rust", actors=actors, target_image=rust_image,
            fault_duration_seconds=duration,
        )
        seal_json(case / "case.json", case_info)
    else:
        save(case / "case.json", case_info)
    (case / "controller.py").write_bytes(CONTROLLER_SOURCE)
    save(case / "before.json", before)
    if free_bytes < 6 * 1024**3:
        raise RuntimeError("less than 6 GiB free in Docker; refusing fault injection")
    save(case / "capacity.json", {"free_bytes": free_bytes})
    for name in [
        "manifest",
        "cases-manifest",
        "benchmark-manifest",
        "benchmark-attempts",
        "fault-history",
        "physical-baseline",
        "fixture",
    ]:
        p = BASE / (name + ".json")
        if p.exists():
            shutil.copy2(p, case / p.name)
    rust_intent = None
    if rust:
        shutil.copytree(BASE / "publication-history", case / "publication-history", symlinks=True)
        rust_intent = rust_disk_intent(case, before, target_name)
    processes, names = {}, {}
    injected = False
    success = False
    disk_removed = False
    with ExitStack() as stack:
        try:
            for role in ["writer", "reader"]:
                name = f"{PROJECT}-{role}-{uuid.uuid4().hex[:12]}"
                names[role] = name
                log = stack.enter_context((case / (role + ".log")).open("w"))
                command, env = fault_actor(case, name, role, case_info)
                processes[role] = subprocess.Popen(
                    command, env=env, stdout=log, stderr=subprocess.STDOUT
                )
            phase(case, "baseline")
            progress(case, processes, 0)
            time.sleep(5)
            live(processes)
            if target_name.startswith("garage"):
                node = int(target_name.removeprefix("garage"))
                affected = [
                    block for block in expected if node in copies.get(block, [])
                ]
                if not affected:
                    raise RuntimeError("target owns no required native block")
                save(case / "affected-blocks.json", affected)
            phase(case, "injection")
            injected = True
            if rust_intent:
                run(["docker", "kill", "--signal", "SIGKILL", before[target_name]["Id"]])
            else:
                compose("kill", "-s", "SIGKILL", target_name)
            stopped = json.loads(run(["docker", "inspect", before[target_name]["Id"]]))[
                0
            ]
            if stopped["State"]["Running"] or stopped["State"]["ExitCode"] != 137:
                raise RuntimeError(
                    "SIGKILL did not stop the exact target with exit 137"
                )
            save(case / "stopped.json", stopped)
            diagnostics(case, {target_name: stopped}, "stopped-target")
            if mode == "disk":
                volume = mounted_volume(stopped, "/data")
                if rust_intent:
                    if volume != rust_intent["data"]:
                        raise RuntimeError("Rust data disk differs from the replacement intent")
                    original = require_rust_disk(
                        volume, rust_intent["resources"]["volumes"][volume]
                    )
                    run(["docker", "container", "rm", stopped["Id"]])
                else:
                    original = json.loads(run(["docker", "volume", "inspect", volume]))[0]
                    if original["Labels"]["com.docker.compose.project"] != PROJECT:
                        raise RuntimeError("refusing foreign disk")
                    compose("rm", "-f", target_name)
                # Metadata may be absent after rm, so use a healthy runtime listing
                # to prove fencing; inspection failure is never interpreted as exit.
                remaining = run(["docker", "ps", "-aq", "--no-trunc"]).split()
                if stopped["Id"] in remaining:
                    raise RuntimeError("old disk owner still registered")
                run(["docker", "volume", "rm", volume])
                disk_removed = True
                save(case / "removed-disk.json", original)
                prepare_disk(case, stopped, rust_intent)
            outage_at = time.time()
            phase(case, "outage")
            time.sleep(30)
            live(processes)
            if target_name.startswith("garage"):
                # RF3/quorum2 with one native node down must still complete
                # new writes and independent reads, not merely keep jobs alive.
                progress(case, processes, outage_at, seconds=60)
            phase(case, "repair")
            started = time.monotonic()
            start_fault_target(target_name, rust_image)
            ready_seconds = time.monotonic() - started
            healthy(case, processes)
            prefix = live_prefix(case, processes)
            repair(case, processes)
            native(case, "wait", processes)
            shutil.copy2(
                case / "physical-recovery.json", case / "preexisting-recovery.json"
            )
            native(prefix, "wait", processes, refresh_pending=True)
            repaired_at = time.time()
            phase(case, "after")
            progress(case, processes, repaired_at)
            check_survivors(before, inventory(), target_name)
            (case / "stop-churn").touch()
            if processes["writer"].wait(timeout=30):
                raise RuntimeError("writer failed")
            if rust and (
                json.loads((case / "churn-run.json").read_text())
                != {"run_id": case_info["id"]}
                or json.loads((case / "writer.json").read_text()).get("stopped_by_controller") is not True
            ):
                raise RuntimeError("Rust writer did not complete the bound disk case")
            live({"reader": processes["reader"]})
            # The fixed live prefix already has every native copy. Include the
            # subsequent steady-state tail in a separate, quiescent final audit.
            phase(case, "reconcile")
            repair(case, {"reader": processes["reader"]})
            verify(case, {"reader": processes["reader"]})
            live({"reader": processes["reader"]})
            phase(case, "verified")
            (case / "stop-reader").touch()
            if processes["reader"].wait(timeout=30):
                raise RuntimeError("reader failed")
            after = inventory()
            check_survivors(before, after, target_name)
            save(case / "after.json", after)
            diagnostics(case, after, "final")
            if rust_intent:
                updated = rust_disk_transition(rust_intent, before, after)
            elif mode == "disk":
                new_volumes = volumes(after)
                if new_volumes[volume] == original["CreatedAt"]:
                    raise RuntimeError("disk was not recreated")
                witness = json.loads((BASE / "fixture.json").read_text())
                witness["volumes"] = new_volumes
                save(BASE / "fixture.json", witness)
            result = report(case) | {
                "mode": mode,
                "target": target_name,
                "ready_seconds": ready_seconds,
                "survivors_unchanged": len(SERVICES) - 1,
                "live_prefix": json.loads(
                    (case / "live-repair-prefix/prefix.json").read_text()
                ),
                "live_prefix_recovery": json.loads(
                    (case / "live-repair-prefix/physical-recovery.json").read_text()
                ),
            }
            if rust_intent:
                rust_reader_complete(case, sum(result["reader"].values()))
                result |= {"s3_driver": "rust", "actors": actors}
            save(case / "result.json", result)
            if not rust_intent:
                print(json.dumps(result, indent=2), flush=True)
            success = True
        finally:
            cleanup_errors = []
            for role, process in processes.items():
                if process.poll() is None:
                    (
                        case / ("stop-churn" if role == "writer" else "stop-reader")
                    ).touch()
                    try:
                        process.wait(timeout=20)
                    except subprocess.TimeoutExpired:
                        try:
                            run(
                                ["docker", "stop", "--time", "5", names[role]],
                                timeout=30,
                            )
                            process.wait(timeout=20)
                        except (subprocess.SubprocessError, OSError) as error:
                            cleanup_errors.append(str(error))
            if injected and not success and not rust_intent:
                try:
                    start_fault_target(target_name)
                    repair(case)
                    native(case, "wait")
                except (subprocess.SubprocessError, OSError, RuntimeError) as error:
                    cleanup_errors.append(str(error))
            # Recover every fsynced attempt, including failed controller cases.
            history()
            save(
                case / "status.json",
                {
                    "passed": success,
                    "disk_removed": disk_removed,
                    "cleanup_errors": cleanup_errors,
                },
            )
            if cleanup_errors:
                raise RuntimeError("cleanup failed: " + "; ".join(cleanup_errors))
    if rust_intent and success:
        witness = json.loads((BASE / "fixture.json").read_text())
        if (
            rust_intent["fixture_sha256"] != witness_digest(BASE / "fixture.json")
            or rust_intent["case_sha256"] != witness_digest(case / "case.json")
        ):
            raise RuntimeError("Bound Rust fixture changed during disk replacement")
        receipt = case / "rust-disk-complete.json"
        seal_json(
            receipt, {"files": rust_disk_witnesses(case), "resources": updated}
        )
        witness.setdefault("rust_disk_cases", {})[case.name] = witness_digest(receipt)
        witness.update(volumes=updated["volumes"], rust_resources=updated)
        completed_rust_disks(witness)
        save(BASE / "fixture.json", witness)
        sync_directory(BASE)
        print(json.dumps(result, indent=2), flush=True)


def teardown():
    driver_check()
    if s3_driver() == "rust":
        rust_teardown()
        return
    fixture_path = BASE / "fixture.json"
    fixture = json.loads(fixture_path.read_text()) if fixture_path.exists() else None
    if fixture and fixture["project"] != PROJECT:
        raise RuntimeError("teardown witness belongs to another project")
    compose("--profile", "tools", "down", "--volumes", "--remove-orphans")
    tag = PROJECT + "-tools:dev"
    if run(["docker", "image", "ls", "-q", tag]).strip():
        run(["docker", "image", "rm", tag])
    label = "label=com.docker.compose.project=" + PROJECT
    remaining = {
        "containers": run(["docker", "ps", "-aq", "--filter", label]).split(),
        "volumes": run(["docker", "volume", "ls", "-q", "--filter", label]).split(),
        "networks": run(["docker", "network", "ls", "-q", "--filter", label]).split(),
        "build_tag": run(["docker", "image", "ls", "-q", tag]).split(),
    }
    if any(remaining.values()):
        raise RuntimeError("teardown left owned resources: " + str(remaining))
    save(
        BASE / "teardown.json",
        {
            "fixture_id": fixture["id"] if fixture else None,
            "project": PROJECT,
            "remaining": remaining,
            "finished": True,
        },
    )


def rust_teardown_witness():
    path = BASE / "rust-teardown-intent.json"
    if path.is_symlink() or not path.is_file():
        raise RuntimeError("Missing sealed Rust teardown intent")
    witness = json.loads(path.read_text())
    binding, cleanup = validate_rust_cleanup(witness["binding"]["resources"])
    if witness != {"binding": binding, "cleanup": cleanup}:
        raise RuntimeError("Rust teardown intent changed")
    resources = binding["resources"]
    if rust_daemon() != resources["daemon"] or not rust_project_empty(resources):
        raise RuntimeError(
            "Rust teardown cannot prove fixture absence on its original daemon"
        )
    return {
        "fixture_id": binding["fixture_id"],
        "teardown_intent_sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
        "finished": True,
    }


def rust_completed():
    marker = BASE / "teardown.json"
    result = rust_teardown_witness()
    if marker.is_symlink() or json.loads(marker.read_text()) != result:
        raise RuntimeError("Invalid completed Rust teardown proof")
    return result


def rust_teardown():
    fixture = BASE / "fixture.json"
    if fixture.is_symlink() or not fixture.is_file():
        raise RuntimeError(
            "Rust teardown requires its matching fixture and cleanup receipt"
        )
    marker = BASE / "teardown.json"
    if marker.exists() or marker.is_symlink():
        rust_completed()
        return
    intent = BASE / "rust-teardown-intent.json"
    if not intent.exists():
        binding, cleanup = validate_rust_cleanup()
        confirm_rust_absence()
        if binding != rust_binding():
            raise RuntimeError("Rust fixture changed before Compose teardown")
        seal_json(intent, {"binding": binding, "cleanup": cleanup})
        compose("--profile", "tools", "down", "--volumes", "--remove-orphans")

    result = rust_teardown_witness()
    generated = ROOT / "config/generated"
    retained = BASE / "generated-config"
    if generated.is_symlink() or retained.is_symlink():
        raise RuntimeError("Refusing linked Rust configuration")
    if generated.exists():
        if retained.exists() or not generated.is_dir():
            raise RuntimeError("Ambiguous generated Rust configuration")
        generated.rename(retained)
        sync_directory(generated.parent)
        sync_directory(BASE)
    seal_json(marker, result)


def rust_retire_completed():
    result = rust_completed()
    token = str(uuid.UUID(result["fixture_id"]))
    archived = BASE.with_name(BASE.name + ".retired-" + token)
    if archived.exists() or archived.is_symlink():
        raise RuntimeError("Rust fixture archive already exists")
    BASE.rename(archived)
    sync_directory(BASE.parent)
    BASE.mkdir()


def retire_removed_fixture():
    marker = BASE / "teardown.json"
    if not marker.exists():
        return
    value = json.loads(marker.read_text())
    fixture_path = BASE / "fixture.json"
    fixture = json.loads(fixture_path.read_text()) if fixture_path.exists() else None
    expected_id = fixture["id"] if fixture else None
    if (
        value["fixture_id"] != expected_id
        or value["project"] != PROJECT
        or value.get("finished") is not True
        or set(value["remaining"]) != {"containers", "volumes", "networks", "build_tag"}
        or any(value["remaining"].values())
    ):
        raise RuntimeError("invalid teardown proof; preserving the old witness")
    extra = {
        "fixture",
        "bootstrap",
        "teardown",
        "block-placement",
        "native-ring",
        "native-health",
        "native-statistics",
        "native-workers",
        "physical-failure",
        "reconciliation",
    }
    archive_oracles(BASE, extra=extra)


def finish_bootstrap():
    # Seed ACKs require all configured copies, not merely the write quorum.
    # A diagnosed interrupted startup can resume this barrier without PUT replay.
    fixture_check(allow_initializing=True)
    if not (BASE / "seed.json").exists() or not (BASE / "manifest.json").exists():
        raise RuntimeError("incomplete seed requires diagnosis; refusing to reseed")
    repair(BASE)
    verify(BASE, refresh_pending=True)
    witness = json.loads((BASE / "fixture.json").read_text())
    witness["stage"] = "ready"
    save(BASE / "fixture.json", witness)


def main():
    os.chdir(ROOT)
    action = sys.argv[1]
    driver_check()
    if action == "python-project-check":
        python_project_check()
        return
    if action in {"up", "docker-down", "repair", "process", "disk", "recover-bootstrap"}:
        python_project_check()
    BASE.mkdir(parents=True, exist_ok=True)
    if s3_driver() == "rust" and action in {"process", "disk"}:
        raise RuntimeError(
            "Rust lifecycle fault parity is unqualified; use the Python lifecycle"
        )
    if action == "driver-check":
        return
    if action == "rust-prepare-runtime":
        if s3_driver() != "rust" or not (BASE / "fixture.json").is_file():
            raise RuntimeError("Run Rust docker-up first; no matching fixture")
        rust_creation_check()
        fixture = json.loads((BASE / "fixture.json").read_text())
        stage = fixture.get("stage")
        if stage not in {"infrastructure", "ready"}:
            raise RuntimeError("Interrupted Rust bootstrap requires diagnosis")
        intent, _ = rust_receipt_paths()
        if intent.exists() or intent.is_symlink():
            raise RuntimeError("Rust cleanup already started; refusing setup")
        if stage == "infrastructure":
            subprocess.run([sys.argv[2], "prepare-runtime"], check=True)
        return
    if action == "rust-test":
        if s3_driver() != "rust":
            raise RuntimeError("This action requires the Rust lifecycle")
        rust_test()
        return
    if action == "rust-disk":
        if s3_driver() != "rust":
            raise RuntimeError("This action requires the Rust lifecycle")
        fault("disk")
        return
    if action == "rust-docker-up":
        if s3_driver() != "rust":
            raise RuntimeError("This action requires the Rust lifecycle")
        if rust_creation_check(retire=True):
            run([sys.executable, str(ROOT / "scripts/config.py")])
            print(
                compose("up", "-d", "--wait", *sorted(SERVICES)), end="", flush=True
            )
            record_rust_infrastructure()
        return
    if action in {"prepare-rust-drop", "record-rust-cleanup"}:
        if s3_driver() != "rust":
            raise RuntimeError("This action requires the Rust lifecycle")
        (prepare_rust_drop if action == "prepare-rust-drop" else record_rust_cleanup)()
        return
    if action == "docker-down":
        teardown()
        return
    if action == "up":
        infrastructure = None
        if s3_driver() == "rust":
            rust_creation_check()
            infrastructure = json.loads((BASE / "fixture.json").read_text())
        else:
            retire_removed_fixture()
        if (BASE / "fixture.json").exists() and not (
            infrastructure and infrastructure.get("stage") == "infrastructure"
        ):
            fixture_check()
            history()
            verify(BASE)
            return
        if (BASE / "manifest.json").exists():
            raise RuntimeError(
                "unbound existing oracle; select a new RESULTS_DIR or diagnose the old fixture"
            )
        before = inventory()
        storage = volumes(before)
        peers = json.loads(Path("config/generated/bootstrap.json").read_text())["peers"]
        layout = api("garage0", "GetClusterLayout")
        roles = {v["id"]: v for v in layout["roles"]}
        if len(roles) != 9 or layout["version"] != 1:
            raise RuntimeError("expected native nine-node layout version one")
        for i, peer in enumerate(peers):
            role = roles[peer.split("@")[0]]
            if role["zone"] != f"zone{i // 3}" or role["capacity"] != 4000000000:
                raise RuntimeError("unexpected native zone/capacity")
        witness = {
            "id": infrastructure["id"] if infrastructure else str(uuid.uuid4()),
            "project": PROJECT,
            "s3_driver": s3_driver(),
            "volumes": storage,
            "peers": peers,
            "native_layout": layout,
            "stage": "initializing",
        }
        if s3_driver() == "rust":
            witness["rust_resources"] = rust_resources(before)
        save(BASE / "bootstrap.json", {"containers": before, "witness": witness})
        save(BASE / "fixture.json", witness)
        tool(BASE, "create")
        tool(BASE, "seed")
        finish_bootstrap()
        return
    if action == "recover-bootstrap":
        witness = json.loads((BASE / "fixture.json").read_text())
        if witness.get("stage") != "initializing":
            raise RuntimeError("only an interrupted bootstrap may use this action")
        finish_bootstrap()
    elif action in {"verify", "repair"}:
        fixture_check()
        if s3_driver() == "rust":
            intent, _ = rust_receipt_paths()
            if intent.exists() or intent.is_symlink():
                raise RuntimeError("Rust cleanup already started; preserving bound evidence")
        history()
        if action == "repair":
            repair(BASE)
        verify(BASE)
    elif action in ["process", "disk"]:
        fault(action)
    else:
        raise ValueError("unknown action")


if __name__ == "__main__":
    main()
