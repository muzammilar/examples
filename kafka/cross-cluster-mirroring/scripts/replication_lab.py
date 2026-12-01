"""Owned kind lifecycle and local workload Jobs for the mirroring recovery tests."""

import contextlib
import hashlib
import json
import os
import re
import selectors
import shutil
import stat
from pathlib import Path
import subprocess
import sys
import time
import tempfile
import uuid

from order_history import native_topology, require_reporter

ROOT = Path(__file__).resolve().parents[1]
STATE = ROOT / "results"
DATA = STATE / "production"
CLUSTER = "kafka-cross-cluster-mirroring"
CONTEXT = "kind-" + CLUSTER
CONFIG = STATE / "kubeconfig"
KUBE = ["kubectl", "--kubeconfig", str(CONFIG), "--context", CONTEXT, "-n", "kafka"]
ENV = os.environ | {"KUBECONFIG": str(CONFIG)}
PRODUCER = "kafka-mirror-witness-producer:dev"
OBSERVER = "kafka-mirror-replication-observer:dev"


def call(args, timeout=90, stdin=None):
    result = subprocess.run(
        args,
        cwd=ROOT,
        env=ENV,
        input=stdin,
        text=True,
        capture_output=True,
        timeout=timeout,
        check=False,
    )
    if result.returncode:
        raise RuntimeError(
            f"{args}: exit={result.returncode}: {result.stderr[-5000:]} {result.stdout[-1000:]}"
        )
    return result.stdout


def save(path, value, replace=False):
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.exists() and not replace:
        raise FileExistsError(path)
    temporary = path.with_name("." + path.name + "." + uuid.uuid4().hex)
    with temporary.open("x") as stream:
        json.dump(value, stream, indent=2)
        stream.write("\n")
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(temporary, path)
    descriptor = os.open(path.parent, os.O_RDONLY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def kube(*args):
    return json.loads(call(KUBE + list(args)))


def wait(check, description, timeout=300):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(1)
    raise RuntimeError(description + " timed out")


def node(name):
    rows = json.loads(call(["docker", "inspect", name], timeout=30))
    if len(rows) != 1:
        raise RuntimeError("ambiguous kind node")
    record = rows[0]
    if (
        record["Name"].lstrip("/") != name
        or record["Config"]["Labels"].get("io.x-k8s.kind.cluster") != CLUSTER
        or not record["State"]["Running"]
    ):
        raise RuntimeError("kind node ownership/state mismatch")
    return record


def owner():
    receipt = json.loads((STATE / "replication-owner.json").read_text())
    nodes = {name: node(name)["Id"] for name in receipt["nodes"]}
    if nodes != receipt["nodes"]:
        raise RuntimeError("owned kind node identities changed")
    control = node(CLUSTER + "-control-plane")
    mounts = [m for m in control["Mounts"] if m["Destination"] == "/var/lab/mirroring"]
    sources = {str(DATA.resolve())}
    if sys.platform == "darwin":
        # Docker Desktop exposes macOS host paths through its Linux VM.
        sources.add("/host_mnt" + str(DATA.resolve()))
    if (
        len(mounts) != 1
        or mounts[0]["Type"] != "bind"
        or mounts[0]["Source"] not in sources
        or not mounts[0]["RW"]
    ):
        raise RuntimeError("external host witness mount is unavailable")
    return receipt


def kind_up():
    if STATE.is_symlink() or DATA.is_symlink() or CONFIG.is_symlink():
        raise RuntimeError("refusing symlinked lab state")
    STATE.mkdir(exist_ok=True)
    DATA.mkdir(exist_ok=True)
    clusters = call(["kind", "get", "clusters"]).splitlines()
    if CLUSTER in clusters:
        owner()
        return
    if (STATE / "replication-owner.json").exists():
        raise RuntimeError(
            "old owner receipt exists; finish kind-down before recreating"
        )
    config = json.loads((ROOT / "config/kind-config.json").read_text())
    if (
        config["name"] != CLUSTER
        or config["nodes"][0]["extraMounts"][0]["hostPath"] != "@WITNESS_HOST_PATH@"
    ):
        raise RuntimeError("invalid example-owned kind template")
    config["nodes"][0]["extraMounts"][0]["hostPath"] = str(DATA.resolve())
    save(STATE / "kind-replication.json", config, replace=True)
    call(
        ["kind", "create", "cluster", "--config", str(STATE / "kind-replication.json")],
        timeout=360,
    )
    names = [
        CLUSTER + "-control-plane",
        CLUSTER + "-worker",
        CLUSTER + "-worker2",
        CLUSTER + "-worker3",
    ]
    save(
        STATE / "replication-owner.json",
        {
            "owner": uuid.uuid4().hex,
            "nodes": {name: node(name)["Id"] for name in names},
        },
    )
    owner()


def _job_path(path):
    path = Path(path).absolute()
    if not path.is_relative_to(STATE) or path.resolve() != path:
        raise RuntimeError("linked or foreign Job evidence refused")
    return path


def _job_file(path):
    path = _job_path(path)
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(descriptor, "rb") as stream:
        before = os.fstat(stream.fileno())
        if not stat.S_ISREG(before.st_mode) or before.st_size > 4 * 2**20:
            raise RuntimeError("expected bounded regular Job evidence")
        value = stream.read(4 * 2**20 + 1)
        after = path.lstat()
        fields = lambda s: (s.st_dev, s.st_ino, s.st_size, s.st_mtime_ns, s.st_ctime_ns)
        if (
            len(value) > 4 * 2**20
            or fields(before) != fields(after)
            or fields(before) != fields(os.fstat(stream.fileno()))
        ):
            raise RuntimeError("Job evidence changed while reading")
        return value


def _job_json(path):
    return json.loads(_job_file(path))


def _run_job_command(argv, *, stdin, timeout):
    limit = 4 * 2**20
    pending = memoryview(stdin.encode("utf-8") if stdin is not None else b"")
    if len(pending) > limit:
        raise RuntimeError("Job API request exceeds 4 MiB")
    deadline = time.monotonic() + timeout
    with (
        subprocess.Popen(
            argv,
            stdin=subprocess.PIPE if pending else subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env={},
        ) as child,
        selectors.DefaultSelector() as ready,
    ):
        outputs = {child.stdout: bytearray(), child.stderr: bytearray()}
        try:
            for stream in outputs:
                ready.register(stream, selectors.EVENT_READ)
            if pending:
                os.set_blocking(child.stdin.fileno(), False)
                ready.register(child.stdin, selectors.EVENT_WRITE)
            while ready.get_map():
                remaining = deadline - time.monotonic()
                events = ready.select(remaining) if remaining > 0 else []
                if not events:
                    raise subprocess.TimeoutExpired(argv, timeout)
                for key, direction in events:
                    stream = key.fileobj
                    if direction == selectors.EVENT_WRITE:
                        try:
                            pending = pending[
                                os.write(stream.fileno(), pending[:16384]) :
                            ]
                        except BrokenPipeError:
                            pending = pending[:0]
                        if not pending:
                            ready.unregister(stream)
                            stream.close()
                        continue
                    chunk = os.read(stream.fileno(), 65536)
                    if not chunk:
                        ready.unregister(stream)
                        continue
                    output = outputs[stream]
                    if len(output) + len(chunk) > limit:
                        raise RuntimeError("Job API/log output exceeds 4 MiB")
                    output.extend(chunk)
            code = child.wait(timeout=max(deadline - time.monotonic(), 0))
        finally:
            if child.poll() is None:
                child.kill()
    return subprocess.CompletedProcess(
        argv,
        code,
        outputs[child.stdout].decode("utf-8"),
        outputs[child.stderr].decode("utf-8"),
    )


@contextlib.contextmanager
def _job_client(expected_sha=None):
    _, pin = require_reporter()
    if expected_sha is not None and pin != expected_sha:
        raise RuntimeError("Job reporter changed during this case")
    raw = _job_file(CONFIG)
    config_sha = hashlib.sha256(raw).hexdigest()
    receipt = owner()
    receipt = receipt | {"nodes": dict(receipt["nodes"])}
    kubectl = shutil.which("kubectl")
    if not kubectl:
        raise RuntimeError("kubectl is required for workload Jobs")
    control = node(CLUSTER + "-control-plane")
    if control["Id"] != receipt["nodes"].get(CLUSTER + "-control-plane"):
        raise RuntimeError("Job control plane differs from owner receipt")
    # client-go may reopen its config. /dev/fd shares offsets on macOS, so use
    # a regular private copy and remove it with the discovery cache on exit.
    with tempfile.TemporaryDirectory(prefix="job-client-", dir=STATE) as cache:
        config = str(Path(cache) / "kubeconfig")
        descriptor = os.open(config, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(descriptor, "wb") as sealed:
            sealed.write(raw)
            sealed.flush()
            os.fsync(sealed.fileno())
        prefix = [
            kubectl,
            "--kubeconfig",
            config,
            "--context",
            CONTEXT,
            "-n",
            "kafka",
            "--cache-dir",
            cache,
        ]

        def invoke(arguments, *, stdin=None, timeout=30, check=True, guard=True):
            if guard:
                current = owner()
                if (
                    current["owner"] != receipt["owner"]
                    or current["nodes"] != receipt["nodes"]
                    or hashlib.sha256(_job_file(CONFIG)).hexdigest() != config_sha
                ):
                    raise RuntimeError("Job cluster/configuration ownership changed")
            if _job_file(Path(config)) != raw:
                raise RuntimeError("private Job configuration changed")
            result = _run_job_command(
                prefix + ["--request-timeout=" + str(timeout) + "s", *arguments],
                stdin=stdin,
                timeout=timeout + 5,
            )
            if check and result.returncode:
                raise RuntimeError("Job kubectl failed: " + result.stderr[-5000:])
            return result

        view = json.loads(
            invoke(
                ["config", "view", "--minify", "--raw", "-o", "json"], guard=False
            ).stdout
        )
        contexts, clusters, users = (
            view.get("contexts", []),
            view.get("clusters", []),
            view.get("users", []),
        )
        if len(contexts) != 1 or len(clusters) != 1 or len(users) != 1:
            raise RuntimeError("expected one private kind context/identity")
        context, cluster, user = contexts[0], clusters[0], users[0]
        if (
            context.get("name") != CONTEXT
            or context.get("context", {}).get("cluster") != cluster.get("name")
            or context.get("context", {}).get("user") != user.get("name")
            or context["context"].get("namespace", "kafka") != "kafka"
        ):
            raise RuntimeError("Job context is not the owned namespace")
        tls, identity = cluster.get("cluster", {}), user.get("user", {})
        if (
            set(tls) != {"server", "certificate-authority-data"}
            or set(identity) != {"client-certificate-data", "client-key-data"}
            or any(
                not isinstance(v, str) or not v
                for v in [tls.get("certificate-authority-data"), *identity.values()]
            )
        ):
            raise RuntimeError(
                "Job kubeconfig must use inline kind certificates without plugins/proxies"
            )
        ports = control["NetworkSettings"]["Ports"].get("6443/tcp") or []
        servers = {
            "https://" + host + ":" + p["HostPort"]
            for p in ports
            for host in ("127.0.0.1", "localhost")
        }
        if (
            tls.get("server") not in servers
            or hashlib.sha256(_job_file(CONFIG)).hexdigest() != config_sha
        ):
            raise RuntimeError("Job API endpoint is not the owned kind control plane")
        yield invoke, pin, receipt


def _job_evidence(mode, request, pin, **values):
    return native_topology("mirror-job-" + mode, expected_sha=pin, **request, **values)


def _write_job_log(path, text):
    path = _job_path(path)
    with path.open("x") as stream:
        stream.write(text)
        stream.flush()
        os.fsync(stream.fileno())


def _launch_job(
    request,
    evidence,
    *,
    gate=None,
    intent_root=None,
    fresh_output=None,
    expected_sha=None,
):
    evidence = _job_path(evidence)
    evidence_key = str(evidence.relative_to(DATA))
    if intent_root is not None:
        intent_root = _job_path(intent_root)
    with _job_client(expected_sha) as (api, pin, owner_receipt):
        request = request | {
            "owner": owner_receipt["owner"],
            "nodes": owner_receipt["nodes"],
        }
        specification = _job_evidence("manifest", request, pin)
        name = request["job_name"]
        if request["profile"] == "retained":
            save(evidence / (name + "-expected.json"), specification)
        if fresh_output is not None:
            fresh_output.mkdir(parents=True, exist_ok=False)
        intent = (intent_root or evidence) / (
            name + "-intent.json"
            if gate is None
            else "intent-" + request["role"] + ".json"
        )
        if gate is not None and os.path.lexists(gate):
            raise RuntimeError("workload start gate already exists")
        _write_job_log(
            intent, json.dumps({"request": request, "reporter_sha256": pin}) + "\n"
        )
        descriptor = os.open(intent.parent, os.O_RDONLY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)
        created = api(
            ["create", "-f", "-", "-o", "json"],
            stdin=json.dumps(specification),
            check=False,
        )
        save(
            evidence / (name + "-create.json"),
            {
                "returncode": created.returncode,
                "stdout": created.stdout,
                "stderr": created.stderr,
            },
        )
        if created.returncode:
            raise RuntimeError("Job create failed or is ambiguous; intent retained")
        job = json.loads(created.stdout)
        pods = wait(
            lambda: json.loads(
                api(["get", "pods", "-l", "job-name=" + name, "-o", "json"]).stdout
            )["items"],
            "owned workload Pod creation",
            60,
        )
        if len(pods) != 1:
            raise RuntimeError("ambiguous owned workload Pod")
        identity = _job_evidence(
            "identity", request, pin, job=job, pod=pods[0], require_ready=False
        )
        pod_name = identity["pod"]

        def observed(ready=False, expected=identity):
            j = json.loads(api(["get", "job", name, "-o", "json"]).stdout)
            p = json.loads(api(["get", "pod", pod_name, "-o", "json"]).stdout)
            return _job_evidence(
                "identity",
                request,
                pin,
                job=j,
                pod=p,
                expected_identity=expected,
                require_ready=ready,
            )

        binary_sha = None
        if gate is not None:
            api(
                ["wait", "pod/" + pod_name, "--for=condition=Ready", "--timeout=180s"],
                timeout=200,
            )
            identity = observed(True)
            container = specification["spec"]["template"]["spec"]["containers"][0]
            binary, image = container["command"][-1], container["image"]
            expected = call(
                [
                    "docker",
                    "run",
                    "--rm",
                    "--pull=never",
                    "--network",
                    "none",
                    "--entrypoint",
                    "sha256sum",
                    image,
                    binary,
                ]
            ).split()[0]
            binary_sha = api(
                ["exec", pod_name, "-c", request["role"], "--", "sha256sum", binary]
            ).stdout.split()[0]
            if (
                len(expected) != 64
                or any(c not in "0123456789abcdef" for c in expected)
                or expected != binary_sha
            ):
                raise RuntimeError("stale workload executable; gate remains closed")
            identity = observed(True, identity)
        record = {
            "name": name,
            "evidence": evidence_key,
            "pod": pod_name,
            "manifest": specification,
            "request": request,
            "identity": identity,
            "reporter_sha256": pin,
            "binary_sha256": binary_sha,
        }
    # Private client descriptors/cache close before publishing a gate or receipt.
    if require_reporter()[1] != pin:
        raise RuntimeError("Job reporter changed before publication")
    save(evidence / (name + "-job.json"), record)
    if gate is not None:
        gate.touch(exist_ok=False)
    return name


def job(case, side, role, output=None, *, expected_sha=None):
    root = DATA / "cases" / case / side
    plan = _job_json(root / "case.json")
    experiment = _job_json(DATA / "cases" / case / "experiment.json")
    name = f"{role}-{side}-{case[:12]}-" + uuid.uuid4().hex[:8]
    relative = ""
    if role == "verify":
        if (
            output is None
            or output.absolute().resolve() != output.absolute()
            or not output.absolute().is_relative_to(root)
        ):
            raise RuntimeError("verification output must belong to this actor")
        output = output.absolute()
        relative = str(output.relative_to(DATA))
    evidence = output if role == "verify" else DATA / "cases" / case
    # One actor intent per side/role prevents a lost-create retry from releasing
    # a previous unknown Job through the same witness gate.
    intent_root = output if role == "verify" else root
    if os.path.lexists(intent_root / ("intent-" + role + ".json")):
        raise RuntimeError("earlier workload Job intent requires diagnosis")
    request = {
        "profile": "actor",
        "role": role,
        "side": side,
        "run_id": case,
        "job_name": name,
        "verification_mode": "verify",
        "plan": plan,
        "experiment": experiment,
        "uid": os.getuid(),
        "gid": os.getgid(),
        "output_relative": relative,
    }
    gate = output / "start" if role == "verify" else root / ("start-" + role)
    return _launch_job(
        request,
        evidence,
        gate=gate,
        intent_root=intent_root,
        fresh_output=output if role == "verify" else None,
        expected_sha=expected_sha,
    )


def retained_job(
    side, topic, run, count, evidence, *, second_run=None, expected_sha=None
):
    name = "retained-" + side + "-" + uuid.uuid4().hex[:16]
    request = {
        "profile": "retained",
        "side": side,
        "topic": topic,
        "run_id": run,
        "count": count,
        "job_name": name,
        "second_run": second_run,
    }
    return _launch_job(request, evidence, expected_sha=expected_sha)


def job_pods(name, *, expected_sha=None):
    with _job_client(expected_sha) as (api, _, _):
        return json.loads(
            api(["get", "pods", "-l", "job-name=" + name, "-o", "json"]).stdout
        )


def completed(name, evidence, *, expected_sha=None):
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,62}", name):
        raise RuntimeError("invalid workload Job name")
    evidence = _job_path(evidence)
    record = _job_json(evidence / (name + "-job.json"))
    if record["evidence"] != str(evidence.relative_to(DATA)):
        raise RuntimeError("Job receipt belongs to another evidence directory")
    pin = record["reporter_sha256"]
    if expected_sha is not None and pin != expected_sha:
        raise RuntimeError("completion reporter pin differs from this case")
    request, identity = record["request"], record["identity"]
    if request["job_name"] != name:
        raise RuntimeError("Job receipt name changed")
    captured = evidence / (name + "-capture-" + uuid.uuid4().hex)
    with _job_client(pin) as (api, _, owner_receipt):
        if (
            request["owner"] != owner_receipt["owner"]
            or request["nodes"] != owner_receipt["nodes"]
        ):
            raise RuntimeError("Job receipt belongs to another cluster generation")

        def observed(original):
            job = pod = None
            try:
                job = json.loads(api(["get", "job", name, "-o", "json"]).stdout)
                pod = json.loads(
                    api(["get", "pod", identity["pod"], "-o", "json"]).stdout
                )
                verdict = _job_evidence(
                    "completion",
                    request,
                    pin,
                    job=job,
                    pod=pod,
                    expected_identity=original,
                )
            except Exception:
                save(
                    captured.with_suffix(".json"),
                    {"job": job, "pod": pod, "qualified": False},
                )
                raise
            return job, pod, verdict

        job, pod, verdict = observed(identity)
        if verdict["state"] == "pending":
            return False
        save(
            captured.with_suffix(".before.json"),
            {"job": job, "pod": pod, "verdict": verdict},
        )
        logs = api(
            [
                "logs",
                identity["pod"],
                "-c",
                job["spec"]["template"]["spec"]["containers"][0]["name"],
            ],
            timeout=90,
            check=False,
        )
        _write_job_log(captured.with_suffix(".stdout"), logs.stdout)
        _write_job_log(captured.with_suffix(".stderr"), logs.stderr)
        after_job, after_pod, after = observed(verdict["identity"])
        save(
            captured.with_suffix(".json"),
            {
                "before": {"job": job, "pod": pod, "verdict": verdict},
                "after": {"job": after_job, "pod": after_pod, "verdict": after},
                "log_returncode": logs.returncode,
                "identity_verified": after["state"] == verdict["state"]
                and logs.returncode == 0,
            },
        )
        if after["state"] != verdict["state"] or (
            logs.returncode and verdict["state"] != "failed"
        ):
            raise RuntimeError("Job changed or native log capture failed")
    prefix = "failed-job-" if verdict["state"] == "failed" else "completed-job-"
    save(evidence / (prefix + name + ".json"), job)
    _write_job_log(evidence / (prefix + name + ".log"), logs.stdout)
    if verdict["state"] == "failed":
        raise RuntimeError(
            "workload failed: "
            + name
            + ("; native log capture failed" if logs.returncode else "")
        )
    return True


def record_images(*tags):
    allowed = {
        PRODUCER,
        OBSERVER,
        "kafka-mirror-producer:dev",
        "kafka-mirror-consumer:dev",
    }
    if not tags or not set(tags) <= allowed:
        raise ValueError("only this example's built images can be recorded")
    path = STATE / "image-ownership.json"
    images = json.loads(path.read_text()) if path.exists() else {}
    for tag in tags:
        rows = json.loads(call(["docker", "image", "inspect", tag]))
        if (
            len(rows) != 1
            or rows[0]["Config"].get("Labels", {}).get("lab.example.system") != CLUSTER
        ):
            raise RuntimeError("built image ownership label mismatch")
        images[tag] = rows[0]["Id"]
    save(path, images, replace=True)


def archive_plan(root, *, owner=None, expected_sha):
    try:
        return native_topology(
            "mirror-archive",
            root=str(root),
            archived=owner is None,
            owner=owner,
            expected_sha=expected_sha,
        )
    except ValueError as error:
        raise RuntimeError(str(error)) from error


def archive_data(receipt, plan, *, expected_sha):
    archive = DATA / "archives" / receipt["owner"]
    if archive.parent.resolve() != archive.parent:
        raise RuntimeError("archive destination became linked; preserve evidence")
    archive.mkdir(parents=True, exist_ok=False)
    for name in plan["entries"]:
        source = DATA / name
        if source.is_symlink():
            raise RuntimeError("archive input became linked; preserve evidence")
        source.rename(archive / name)
    if (
        archive_plan(archive, expected_sha=expected_sha) != plan
        or {path.name for path in DATA.iterdir()} - {"archives", "cleanups"}
    ):
        raise RuntimeError("history evidence changed during archival")
    save(archive / "manifest.json", {"owner": receipt, "sha256": plan["sha256"]})
    return archive


def kind_down():
    _, reporter_sha = require_reporter()

    def config_digest():
        try:
            return native_topology(
                "sealed-file-digest", expected_sha=reporter_sha, path=str(CONFIG)
            )
        except ValueError as error:
            raise RuntimeError(str(error)) from error

    config = config_digest()
    receipt = owner()
    namespaces = kube("get", "namespace", "-o", "json")["items"]
    if any(row["metadata"]["name"] == "kafka" for row in namespaces):
        raise RuntimeError("run make down before deleting owned kind")
    plan = archive_plan(DATA, owner=receipt["owner"], expected_sha=reporter_sha)
    inventory = STATE / "image-ownership.json"
    if inventory.exists():
        for tag, expected in json.loads(inventory.read_text()).items():
            rows = json.loads(call(["docker", "image", "inspect", tag]))
            if (
                len(rows) != 1
                or rows[0]["Id"] != expected
                or rows[0]["Config"].get("Labels", {}).get("lab.example.system")
                != CLUSTER
            ):
                raise RuntimeError(
                    "refusing cleanup of a changed/unowned image: " + tag
                )
        remaining = json.loads(inventory.read_text())
        for tag in list(remaining):
            call(["docker", "image", "rm", tag])
            del remaining[tag]
            save(inventory, remaining, replace=True)
    if config_digest() != config:
        raise RuntimeError("private kubeconfig changed before kind deletion")
    call(
        ["kind", "delete", "cluster", "--name", CLUSTER, "--kubeconfig", str(CONFIG)],
        timeout=180,
    )
    if CLUSTER in call(["kind", "get", "clusters"]).splitlines():
        raise RuntimeError("kind cluster still exists")
    archive = archive_data(receipt, plan, expected_sha=reporter_sha)
    save(
        DATA / "cleanups" / (receipt["owner"] + ".json"),
        {"owner": receipt, "archive": str(archive.relative_to(DATA))},
    )
    CONFIG.unlink(missing_ok=True)
    (STATE / "replication-owner.json").unlink()
    inventory.unlink(missing_ok=True)
