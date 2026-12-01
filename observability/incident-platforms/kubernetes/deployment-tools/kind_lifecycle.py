"""Create, install and remove only this example's private kind deployment."""

import json
import hashlib
import subprocess
import sys
import time

from evidence_check import check, digest, preflight

from lab import (
    ROOT,
    RESULTS,
    CONFIG,
    CLUSTER,
    CONTEXT,
    NAMESPACE,
    DOCKER,
    HELM,
    NODE_IMAGE,
    run,
    kubectl,
    node,
    chart,
    save,
    witnesses,
)


def kind_up():
    preflight(ROOT)
    competitors = run(
        [
            *DOCKER,
            "ps",
            "--format",
            '{{.Names}} {{.Label "com.docker.compose.project"}} {{.Label "io.x-k8s.kind.cluster"}}',
        ]
    ).stdout.splitlines()
    if any(
        "obs-incident-platforms" in name or "obs-clickstack-multi-instance" in name
        for name in competitors
    ):
        raise RuntimeError(
            "Stop/preserve active Compose telemetry labs before kind setup"
        )
    other_clusters = {
        "clickstack-incident",
        "signoz-incident",
        "openobserve-incident",
        "grafana-incident",
    } - {CLUSTER}
    if any(
        any(name.endswith(" " + other) for other in other_clusters)
        for name in competitors
    ):
        raise RuntimeError("Stop/preserve the other telemetry kind lab before setup")
    run([sys.executable, "scripts/prepare.py"])
    input_hash = hashlib.sha256(
        (ROOT / ".build/incident-workload/source.sha256").read_bytes()
    ).hexdigest()
    receipt_file = RESULTS / "workload-build.json"
    existing = run([*DOCKER, "image", "inspect", CONFIG["workload_image"]], check=False)
    receipt = json.loads(receipt_file.read_text()) if receipt_file.exists() else {}
    image_id = json.loads(existing.stdout)[0]["Id"] if not existing.returncode else None
    if not check(
        ROOT,
        "reuse-build",
        receipt=receipt,
        image=CONFIG["workload_image"],
        image_id=image_id,
        input_hash=input_hash,
    ):
        built = run(
            [
                *DOCKER,
                "build",
                "--tag",
                CONFIG["workload_image"],
                str(ROOT / ".build/incident-workload"),
            ]
        )
        (RESULTS / "workload-build.log").write_text(built.stdout + built.stderr)
        image_id = json.loads(
            run([*DOCKER, "image", "inspect", CONFIG["workload_image"]]).stdout
        )[0]["Id"]
        save(
            receipt_file,
            {
                "image": CONFIG["workload_image"],
                "image_id": image_id,
                "input_manifest_sha256": input_hash,
                "scope": "Owned successful Docker build; Go vet/tests run in its Dockerfile; Dockerfile and all source inputs included",
            },
        )
    for build in CONFIG.get("service_builds", []):
        run(
            [
                *DOCKER,
                "build",
                "--tag",
                build["image"],
                "--file",
                str(ROOT / build["dockerfile"]),
                str(ROOT / build["context"]),
            ]
        )
    from image_import import anonymous_docker

    for image in CONFIG["backend_images"]:
        if run([*DOCKER, "image", "inspect", image], check=False).returncode:
            if "@sha256:" not in image:
                raise RuntimeError("Public backend image must have an immutable digest")
            run([*anonymous_docker(), "pull", image])
    capacity = json.loads(
        run(
            [
                *DOCKER,
                "run",
                "--rm",
                "--network",
                "none",
                CONFIG["workload_image"],
                "--mode=filesystem",
            ]
        ).stdout
    )
    save(RESULTS / "capacity-before-kind.json", capacity)
    if capacity["filesystem_available_bytes"] < 8 * 2**30:
        raise RuntimeError("Fewer than 8 GiB free before kind creation")
    names = run(["kind", "get", "clusters"]).stdout.split()
    if CLUSTER in names:
        existing = node()
        if not existing["State"]["Running"]:
            run([*DOCKER, "start", existing["Id"]])
    else:
        if (RESULTS / "cluster-owner.json").exists():
            raise RuntimeError(
                "Prior cluster receipt exists; inspect absent cluster before recreation"
            )
        specification = {
            "kind": "Cluster",
            "apiVersion": "kind.x-k8s.io/v1alpha4",
            "networking": {"podSubnet": "10.244.0.0/16"},
            "nodes": [
                {
                    "role": "control-plane",
                    "extraMounts": [
                        {"hostPath": str(RESULTS), "containerPath": "/lab-evidence"}
                    ],
                }
            ],
        }
        save(ROOT / ".build/kind.json", specification)
        run(
            [
                "kind",
                "create",
                "cluster",
                "--name",
                CLUSTER,
                "--image",
                NODE_IMAGE,
                "--config",
                str(ROOT / ".build/kind.json"),
                "--kubeconfig",
                str(RESULTS / "kubeconfig"),
                "--wait",
                "180s",
            ]
        )
        row = node(require_receipt=False)
        save(
            RESULTS / "cluster-owner.json",
            {"container_id": row["Id"], "context": CONTEXT, "cluster": CLUSTER},
        )
    owned = node()
    images = [CONFIG["workload_image"], *CONFIG["backend_images"]]
    pending = []
    for image in images:
        # Immutable native images already registered in this node do not need
        # another archive/unpack. Reimport mutable workload/service tags so
        # source verification can never silently use an earlier build.
        present = run(
            [*DOCKER, "exec", owned["Name"].lstrip("/"), "crictl", "inspecti", image],
            check=False,
        )
        if "@sha256:" not in image or present.returncode:
            pending.append(image)
    missing_bytes = sum(
        int(run([*DOCKER, "image", "inspect", "--format", "{{.Size}}", image]).stdout)
        for image in pending
    )
    save(
        RESULTS / "image-import-plan.json",
        {
            "pending": pending,
            "cached_immutable": [image for image in images if image not in pending],
            "pending_bytes": missing_bytes,
        },
    )
    free = (
        int(
            run(
                [
                    *DOCKER,
                    "exec",
                    owned["Name"].lstrip("/"),
                    "df",
                    "-Pk",
                    "/var/lib/containerd",
                ]
            )
            .stdout.splitlines()[-1]
            .split()[3]
        )
        * 1024
    )
    if free < missing_bytes + 8 * 2**30:
        raise RuntimeError(
            "Insufficient free disk for native imports plus 8 GiB reserve; preserve empty cluster"
        )
    from image_import import register_index

    for image in pending:
        arch = run(
            [*DOCKER, "image", "inspect", "--format", "{{.Architecture}}", image]
        ).stdout.strip()
        exported = subprocess.Popen(
            [*DOCKER, "save", "--platform", "linux/" + arch, image],
            stdout=subprocess.PIPE,
        )
        imported = subprocess.run(
            [
                *DOCKER,
                "exec",
                "-i",
                owned["Name"].lstrip("/"),
                "ctr",
                "--namespace",
                "k8s.io",
                "images",
                "import",
                "--digests",
                "-",
            ],
            stdin=exported.stdout,
            capture_output=True,
        )
        exported.stdout.close()
        if exported.wait() or imported.returncode:
            raise RuntimeError(
                "Image import failed: " + image + " " + imported.stderr.decode()[-1000:]
            )
        register_index(image, owned["Name"].lstrip("/"), arch)
    post_import_free = (
        int(
            run(
                [
                    *DOCKER,
                    "exec",
                    owned["Name"].lstrip("/"),
                    "df",
                    "-Pk",
                    "/var/lib/containerd",
                ]
            )
            .stdout.splitlines()[-1]
            .split()[3]
        )
        * 1024
    )
    if post_import_free < 8 * 2**30:
        raise RuntimeError("Less than 8 GiB reserve after import; no workload started")
    information = json.loads(run([*DOCKER, "info", "--format", "{{json .}}"]).stdout)
    save(
        RESULTS / "environment.json",
        {
            "docker": {
                key: information.get(key)
                for key in [
                    "NCPU",
                    "MemTotal",
                    "Architecture",
                    "KernelVersion",
                    "ServerVersion",
                    "Driver",
                ]
            },
            "roles": CONFIG["roles"],
            "backend_images": CONFIG["backend_images"],
            "topology": "One owned kind control-plane worker on one local Docker VM; no independent host/disk failure domains",
            "disk_class": "Local Docker VM filesystem; physical device class unverified",
            "client": {
                "implementation": "Go incident-workload, pinned go.mod/go.sum",
                "http_timeout_s": 30,
                "connect_timeout_s": 5,
                "connections_per_host": 4,
                "max_idle_connections_per_host": 4,
                "retries": "No application replay; ambiguous requests reconciled from source history",
                "batch_items": {"metrics": 1000, "logs": 1000, "traces": 30},
            },
        },
    )
    save(
        RESULTS / "kubernetes-version.json",
        json.loads(kubectl("version", "--output=json").stdout),
    )


def install():
    preflight(ROOT)
    node()
    attempt = RESULTS / "install-attempts" / str(time.time_ns())
    attempt.mkdir(parents=True)
    if CONFIG.get("manifests"):
        applied = kubectl(
            "apply", "--kustomize", str(ROOT / CONFIG["manifests"]), check=False
        )
        (attempt / "manifests-install.log").write_text(applied.stdout + applied.stderr)
        if applied.returncode:
            raise RuntimeError("Native manifests failed; inspect retained install log")
        for resource in CONFIG["rollouts"]:
            result = kubectl(
                "rollout", "status", resource, "--timeout=300s", check=False
            )
            (attempt / (resource.replace("/", "-") + "-rollout.log")).write_text(
                result.stdout + result.stderr
            )
            if result.returncode:
                raise RuntimeError("Native rollout failed: " + resource)
    for release in CONFIG["releases"]:
        archive = chart(release)
        initial_overrides = []
        if release.get("initial_set"):
            installed = json.loads(
                run(
                    [
                        *HELM,
                        "list",
                        "--filter",
                        "^" + release["name"] + "$",
                        "--output=json",
                    ]
                ).stdout
            )
            if not installed:
                for key, value in release["initial_set"].items():
                    initial_overrides.extend(["--set", key + "=" + str(value)])
        result = run(
            [
                *HELM,
                "upgrade",
                "--install",
                release["name"],
                str(archive),
                "--create-namespace",
                "--values",
                str(ROOT / release["values"]),
                *initial_overrides,
                *(["--wait"] if release.get("wait", True) else []),
                "--timeout",
                "5m",
            ],
            check=False,
        )
        (attempt / (release["name"] + "-install.log")).write_text(
            result.stdout + result.stderr
        )
        if result.returncode:
            raise RuntimeError("Helm deployment failed; inspect retained install log")
    if CONFIG.get("bootstrap_script"):
        run([sys.executable, CONFIG["bootstrap_script"]])
    if CONFIG.get("health_backend"):
        from jobs import workload_job, finish_job
        import uuid

        job = workload_job(
            "health-" + uuid.uuid4().hex[:16],
            ["--mode=health", "--backend=" + CONFIG["health_backend"]],
        )
        finish_job(job, RESULTS / "native-health.log")
    save(
        RESULTS / "installed-pods.json",
        json.loads(kubectl("get", "pods", "-o", "json").stdout),
    )
    from workload import control

    control()


def remove():
    from workload import verify_all

    node()
    verify_all()
    for release in reversed(CONFIG["releases"]):
        run([*HELM, "uninstall", release["name"], "--wait", "--timeout", "180s"])
    kubectl("delete", "namespace", NAMESPACE, "--wait=true", "--timeout=180s")
    save(
        RESULTS / "verified-down.json",
        {
            "cluster_id": node()["Id"],
            "context": CONTEXT,
            "verified": True,
            "witnesses": witnesses(),
            "completed_unix_s": time.time(),
        },
    )


def destroy():
    row = node()
    config = RESULTS / "kubeconfig"
    config_sha = digest(config)
    path = RESULTS / "verified-down.json"
    receipt_sha = digest(path)
    receipt = json.loads(path.read_text())
    expected = witnesses()
    check(
        ROOT,
        "verified-teardown",
        receipt=receipt,
        container_id=row["Id"],
        context=CONTEXT,
        witnesses=expected,
    )
    if kubectl(
        "get", "namespace", NAMESPACE, "--ignore-not-found=true", "--output=json"
    ).stdout.strip():
        raise RuntimeError("Example namespace still exists")
    if (
        digest(config) != config_sha
        or digest(path) != receipt_sha
        or witnesses() != expected
    ):
        raise RuntimeError("Verified teardown evidence changed during admission")
    run(
        [
            "kind",
            "delete",
            "cluster",
            "--name",
            CLUSTER,
            "--kubeconfig",
            str(config),
        ]
    )
    (RESULTS / "kubeconfig").unlink(missing_ok=True)
    (RESULTS / "cluster-owner.json").rename(
        RESULTS / ("cluster-owner-deleted-" + str(time.time_ns()) + ".json")
    )
    save(
        RESULTS / "kind-down.json",
        {"cluster": CLUSTER, "context": CONTEXT, "owned_kubeconfig_removed": True},
    )


if __name__ == "__main__":
    mode = sys.argv[1]
    if mode == "kind-up":
        kind_up()
    elif mode == "up":
        install()
    elif mode == "down":
        remove()
    elif mode == "kind-down":
        destroy()
    elif mode == "preserve-stop":
        row = node()
        run([*DOCKER, "stop", row["Id"]])
        save(
            RESULTS / "preserved-stop.json",
            {
                "container_id": row["Id"],
                "data_retained": True,
                "verified_for_destruction": False,
            },
        )
    else:
        raise ValueError("Unknown owned kind operation")
