"""Host-only Compose control; no Docker socket is exposed to the workload."""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import platform
import resource
import signal
import stat
import subprocess
import sys
import threading
import time
import traceback
import uuid

ROOT = Path(__file__).absolute().parents[1]
for source in (ROOT / "scripts/production.py", ROOT / "app/history.py"):
    if not source.is_file() or any(
        parent.is_symlink() for parent in (source, *source.parents)
    ):
        raise RuntimeError("Missing or linked host-controller source: " + str(source))
ROOT = ROOT.resolve()
sys.path.insert(0, str(ROOT / "app"))
import history

PROJECT = "duckdb-zfs-recovery"
COMPOSE_FILES = [str(ROOT / "docker-compose.yml")]
if os.environ.get("COMPOSE_FILE") == ":".join(
    [*COMPOSE_FILES, str(ROOT / "deploy/compose.python.yml")]
):
    COMPOSE_FILES.append(str(ROOT / "deploy/compose.python.yml"))
elif os.environ.get("COMPOSE_FILE", "") not in ("", COMPOSE_FILES[0]):
    raise RuntimeError("COMPOSE_FILE must select this example's base file or documented legacy profile")
for filename in COMPOSE_FILES:
    path = Path(filename)
    if not path.is_file() or any(
        parent.is_symlink() for parent in (path, *path.parents)
    ):
        raise RuntimeError("Missing or linked example Compose file: " + filename)
COMPOSE = [
    "docker", "compose", "--env-file", "/dev/null", "--project-name", PROJECT,
    "--project-directory", str(ROOT),
    *(argument for path in COMPOSE_FILES for argument in ("--file", path)),
    "--profile", "tools",
]
CONTROLLER_SERVICES = ("controller", "live-controller", "archive-controller")
ARCHIVE_IMAGE = "duckdb-zfs-archive-controller:dev"
AUDIT_SOURCES = (
    "CMakeLists.txt",
    "availability.cpp",
    "history.cpp",
    "history.hpp",
    "journal.cpp",
    "journal.hpp",
    "main.cpp",
    "resource_summary.cpp",
    "retirement.cpp",
    "runtime_admission.cpp",
    "suite_completion.cpp",
    "prelaunch.cpp",
    "prelaunch.hpp",
    "prelaunch-case.json",
    "prelaunch-case.hpp.in",
)


def host_archive_session_check():
    """A crashed or uncertain native session blocks later lifecycle commands."""
    marker = ROOT / "results/host-archive-session.json"
    try:
        marker.lstat()
    except FileNotFoundError:
        return
    info = marker.lstat()
    if (
        any(path.is_symlink() for path in (marker, *marker.parents))
        or not stat.S_ISREG(info.st_mode)
        or stat.S_IMODE(info.st_mode) != 0o600
        or info.st_uid != os.getuid()
        or info.st_nlink != 1
    ):
        raise RuntimeError(
            "unowned host archive session fence; manual diagnosis required"
        )
    receipt = json.loads(marker.read_text())
    # Only the currently supervised preflight child can use its parent's session.
    if (
        len(sys.argv) > 1
        and sys.argv[1] == "archive-session-preflight"
        and isinstance(receipt, dict)
        and type(receipt.get("controller_pid")) is int
        and receipt["controller_pid"] == os.getppid()
        and receipt["nonce"] == os.environ.get("DUCKLAB_HOST_ARCHIVE_SESSION_NONCE")
        and receipt["nonce"].startswith(PROJECT + "-archive-")
        and len(receipt["nonce"]) == len(PROJECT + "-archive-") + 32
    ):
        return
    raise RuntimeError(
        "host archive session active or unresolved; manual diagnosis required: "
        + str(marker)
    )


def run(command, timeout=60, *, env=None):
    if Path(command[0]).name == "docker":
        host_archive_session_check()
    return subprocess.run(
        command,
        cwd=ROOT,
        check=True,
        text=True,
        capture_output=True,
        timeout=timeout,
        env=env,
    ).stdout.strip()


def runtime_admission(mode, **request):
    return reduce_audit("runtime-admission", {"mode": mode, **request})


def inspect(name):
    value = json.loads(run(["docker", "inspect", name]))[0]
    return runtime_admission(
        "owned-container",
        container=value,
        project=PROJECT,
        root=str(ROOT),
        cwd=str(Path.cwd()),
    )


def key_path_check():
    """Keys stay beneath real example-owned directories; missing state is valid."""
    host_archive_session_check()
    directories = [*reversed((ROOT, *ROOT.parents)), ROOT / "state", ROOT / "state/ssh"]
    for path in directories:
        try:
            info = path.lstat()
        except FileNotFoundError:
            continue
        if not stat.S_ISDIR(info.st_mode):
            raise RuntimeError(
                "refuse linked or non-directory key ancestry: " + str(path)
            )
    for name in ("id_ed25519", "id_ed25519.pub"):
        path = ROOT / "state/ssh" / name
        try:
            info = path.lstat()
        except FileNotFoundError:
            continue
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise RuntimeError("refuse linked or non-regular lab key: " + str(path))


def compose_request():
    key_path_check()
    if os.environ.get("COMPOSE_PROJECT_NAME") not in (None, "", PROJECT):
        raise RuntimeError("expected this example's Compose project")
    compose = json.loads(run(COMPOSE + ["config", "--format", "json"]))
    return {"project": PROJECT, "compose": compose}


def guest_owners():
    owners = run(COMPOSE + ["ps", "--all", "--quiet", "primary", "standby"]).split()
    return [inspect(identity) for identity in owners]


def boot_profile_check():
    request = compose_request()
    # Reject a conflicting selection before inspecting existing owners.
    runtime_admission("boot-profile", **request, containers=[])
    runtime_admission("boot-profile", **request, containers=guest_owners())


def cleanup_compose_check():
    runtime_admission("cleanup-compose", **compose_request())


def down_preflight():
    cleanup_compose_check()
    guest_owners()


def state(value):
    return {
        "id": value["Id"],
        "image": value["Image"],
        "state": value["State"],
        "cpus": value["HostConfig"]["NanoCpus"] / 1e9,
        "memory_limit_bytes": value["HostConfig"]["Memory"],
        "swap_limit_bytes": value["HostConfig"]["MemorySwap"],
    }


SAMPLE = """import json, pathlib, time
p=pathlib.Path('/sys/fs/cgroup'); out={'utc_ns':time.time_ns(),'monotonic_ns':time.monotonic_ns()}
for name in ('cpu.stat','cpu.max','memory.current','memory.peak','memory.events','memory.max','memory.swap.max','io.stat'):
 try:out[name]=(p/name).read_text()
 except OSError as e:out[name]={'unavailable':str(e)}
out['network']=pathlib.Path('/proc/net/dev').read_text()
out['process_started_ticks']=pathlib.Path('/proc/1/stat').read_text().split(') ',1)[1].split()[19]
out['storage']={}
for f in pathlib.Path('/state').glob('*'):
 if f.is_file():
  s=f.stat();out['storage'][f.name]={'logical_bytes':s.st_size,'allocated_bytes':s.st_blocks*512}
print(json.dumps(out))
"""


def wait_healthy(container, timeout=900):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = inspect(container)
        if not value["State"]["Running"]:
            raise RuntimeError("owned guest exited during restart")
        if value["State"].get("Health", {}).get("Status") == "healthy":
            return value
        time.sleep(1)
    raise RuntimeError("owned guest health deadline exceeded")


class Resources:
    def __init__(self, root, names):
        self.root, self.names = root, names
        self.stop = threading.Event()
        self.error = None
        self.thread = threading.Thread(target=self.collect_checked)
        self.thread.start()

    def collect_checked(self):
        try:
            self.collect()
        except BaseException:
            self.error = traceback.format_exc()
            self.stop.set()

    def collect(self):
        with (self.root / "resources.jsonl").open("x") as stream:
            while not self.stop.is_set():
                for role, name in self.names.items():
                    started = time.monotonic_ns()
                    try:
                        if name == "@controllers":
                            candidates = [
                                line.split()[0]
                                for line in run(
                                    [
                                        "docker",
                                        "ps",
                                        "--filter",
                                        "label=com.docker.compose.project=" + PROJECT,
                                        "--format",
                                        '{{.ID}} {{.Label "com.docker.compose.service"}}',
                                    ]
                                ).splitlines()
                                if line.split()[-1] in CONTROLLER_SERVICES
                            ]
                            if len(candidates) != 1:
                                raise RuntimeError(
                                    "no single active example controller"
                                )
                            name = candidates[0]
                        value = json.loads(
                            run(
                                ["docker", "exec", name, "python3", "-c", SAMPLE],
                                timeout=8,
                            )
                        )
                    except (
                        subprocess.SubprocessError,
                        json.JSONDecodeError,
                        RuntimeError,
                    ) as error:
                        value = {"unavailable": str(error)}
                    history.emit(
                        stream,
                        {
                            "role": role,
                            "started_ns": started,
                            "ended_ns": time.monotonic_ns(),
                            "sample": value,
                        },
                    )
                self.stop.wait(1)

    def finish(self):
        self.stop.set()
        self.thread.join(30)
        if self.thread.is_alive():
            raise RuntimeError("resource collector did not stop")
        if self.error:
            raise RuntimeError("resource collector failed: " + self.error)


def resource_summary(root, records=None):
    records = history.events(root / "resources.jsonl") if records is None else records
    return reduce_audit("resource-summary", records)


def reduce_audit(operation, records=None, *, paths=(), timeout=120):
    binary = native_audit_binary()
    before = audit_identity(binary)
    receipt = run([str(binary), "source-sha256"], env={})
    if receipt != before[0] or audit_identity(binary) != before:
        raise RuntimeError(f"native {operation} reducer differs from current source")
    output = subprocess.run(
        [str(binary), operation, *map(str, paths)],
        cwd=ROOT,
        input=(
            json.dumps(records, allow_nan=False, separators=(",", ":"))
            if records is not None
            else None
        ),
        text=True,
        capture_output=True,
        env={},
        timeout=timeout,
    )
    if output.returncode:
        raise RuntimeError(
            output.stderr.strip() or f"native {operation} reduction failed"
        )
    if audit_identity(binary) != before:
        raise RuntimeError(f"native {operation} reducer changed during the operation")
    return json.loads(output.stdout)


def source_hashes(*, include_guest_archive=False):
    paths = [
        *ROOT.glob("app/*.py"),
        ROOT / "scripts/production.py",
        *ROOT.glob("recovery-audit/*.cpp"),
        *ROOT.glob("recovery-audit/*.hpp"),
        *(ROOT / "recovery-audit" / name for name in AUDIT_SOURCES),
        ROOT / "Makefile",
        ROOT / "docker-compose.yml",
        ROOT / "deploy/compose.python.yml",
        ROOT / "vm/Dockerfile",
        ROOT / "vm/boot.py",
        ROOT / "vm-boot/compose.native.yml",
        ROOT / "vm-boot/linux-build.nix",
        *(
            path
            for directory in ("vm-boot", "host-control")
            for path in (ROOT / directory).iterdir()
            if path.name == "CMakeLists.txt" or path.suffix in {".cpp", ".hpp"}
        ),
        ROOT / ".dockerignore",
        ROOT / "config/live-contract.json",
        *(ROOT / "host-archive" / name for name in HOST_ARCHIVE_SOURCES),
    ]
    if include_guest_archive:
        paths.extend(
            ROOT / "guest-archive" / name
            for name in (
                "CMakeLists.txt",
                "archive.cpp",
                "archive.hpp",
                "main.cpp",
                "tests.cpp",
                "linux-build.nix",
                "runtime-bundle.nix",
                "install-runtime.sh",
            )
        )
    return {
        str(p.relative_to(ROOT)): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in sorted(paths)
    }


def availability(root):
    return reduce_audit(
        "availability",
        {
            "phases": history.events(root / "phases.jsonl"),
            "writer": [
                row
                for journal in sorted(root.glob("writer-*.jsonl"))
                for row in history.events(journal)
            ],
            "reader": history.events(root / "reader.jsonl"),
        },
    )


def history_image_preflight(service="controller", image=None):
    if not history.native_enabled():
        return
    key_path_check()
    env = None if image is None else dict(os.environ, DUCKLAB_ARCHIVE_IMAGE_REF=image)
    receipt = json.loads(
        run(
            COMPOSE
            + [
                "run",
                "--rm",
                "--pull",
                "never",
                "--entrypoint",
                "/opt/venv/bin/python",
                service,
                "-c",
                "import json,sys;sys.path.insert(0,'/opt/lab/app');import history;print(json.dumps(history.runtime_proof()))",
            ],
            env=env,
        )
    )
    if (
        not isinstance(receipt, dict)
        or receipt.get("mode") != "cpp"
        or receipt.get("source_sha256") != audit_source_sha256()
        or receipt.get("adapter_sha256")
        != hashlib.sha256((ROOT / "app/history_native.py").read_bytes()).hexdigest()
    ):
        raise RuntimeError(
            "tools image lacks the current native history reducer; rebuild it before opting in"
        )


def crash():
    key_path_check()
    history_image_preflight("live-controller")
    host_started = time.monotonic()
    host_cpu_before = resource.getrusage(resource.RUSAGE_SELF)
    child_cpu_before = resource.getrusage(resource.RUSAGE_CHILDREN)
    base = (ROOT / os.environ.get("RESULTS_DIR", "results/manual")).resolve()
    if not base.is_relative_to(ROOT / "results"):
        raise RuntimeError("results must remain inside this example's ignored results/")
    root = base / "live" / uuid.uuid4().hex
    root.mkdir(parents=True)
    lock = (ROOT / "results/production.lock").open("a")
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    config = {
        "table": "live_" + root.name,
        "rows": int(os.environ.get("ROWS", "2000000")),
        "customers": int(os.environ.get("CUSTOMERS", "10000")),
        "clients": int(os.environ.get("CLIENTS", "4")),
        "batch_rows": int(os.environ.get("LIVE_BATCH_ROWS", "1000")),
        "delay_seconds": float(os.environ.get("LIVE_WRITE_DELAY_S", "0.5")),
        "reader_delay_seconds": 0.2,
        "baseline_seconds": 10,
        "recovered_seconds": 10,
        "source_sha256": source_hashes(),
        "scope": "Retained-disk guest crash with beta Quack; functional correctness/recovery, not physical host power loss, independent-host HA or capacity comparison.",
    }
    if (
        config["rows"] < 1000
        or not 1 <= config["customers"] <= config["rows"]
        or not 1 <= config["clients"] <= 8
        or not 1 <= config["batch_rows"] <= 10000
        or not 0.1 <= config["delay_seconds"] <= 10
    ):
        raise ValueError("invalid bounded live workload configuration")
    history.save(root / "config.json", config)
    config_sha = hashlib.sha256((root / "config.json").read_bytes()).hexdigest()
    initial = {}
    names = {}
    for role in ("primary", "standby"):
        names[role] = run(COMPOSE + ["ps", "--all", "-q", role])
        initial[role] = state(inspect(names[role]))
        if (
            (role == "primary" and not initial[role]["state"]["Running"])
            or initial[role]["cpus"] != 2
            or initial[role]["memory_limit_bytes"] != 3 * 1024**3
        ):
            raise RuntimeError("expected running VM with original resource budget")
    # This profile does not replicate its table to standby. Stop that unused VM
    # before the recorded workload so independent functional labs fit the host.
    run(COMPOSE + ["stop", "standby"])
    initial["standby"] = state(inspect(names["standby"]))
    if initial["standby"]["state"]["Running"]:
        raise RuntimeError("unused standby did not stop")
    name = PROJECT + "-live-" + root.name
    names["controller"] = name
    history.save(
        root / "environment.json",
        {
            "host_system": platform.system(),
            "host_kernel": platform.release(),
            "host_architecture": platform.machine(),
            "docker": json.loads(run(["docker", "info", "--format", "{{json .}}"])),
            "vms": initial,
            "co_tenancy": run(["docker", "ps", "--format", "{{.Names}} {{.Image}}"]),
            "cpu_model": run(["sysctl", "-n", "machdep.cpu.brand_string"])
            if platform.system() == "Darwin"
            else platform.processor(),
        },
    )
    collector = Resources(
        root, {role: name for role, name in names.items() if role != "standby"}
    )
    container = None
    original_error = None
    try:
        container = run(
            COMPOSE
            + [
                "run",
                "-d",
                "--name",
                name,
                "live-controller",
                "/results/live/" + root.name,
            ]
        )
        history.save(root / "controller-started.json", state(inspect(container)))
        image_sources = json.loads(
            run(
                [
                    "docker",
                    "exec",
                    container,
                    "python3",
                    "-c",
                    "import hashlib,json,pathlib; p=pathlib.Path('/opt/lab/app'); print(json.dumps({'app/'+f.name:hashlib.sha256(f.read_bytes()).hexdigest() for f in p.glob('*.py')}))",
                ]
            )
        )
        if image_sources != {
            name: digest
            for name, digest in config["source_sha256"].items()
            if name.startswith("app/")
        }:
            raise RuntimeError(
                "workload image does not contain the tested application sources"
            )
        deadline = time.monotonic() + 1800
        while time.monotonic() < deadline:
            if collector.error:
                raise RuntimeError("resource collector failed during the run")
            current = inspect(container)
            if not current["State"]["Running"]:
                break
            if (root / "restart-request.json").exists() and not (
                root / "restart-complete.json"
            ).exists():
                dead = inspect(names["primary"])
                if dead["State"]["Running"]:
                    time.sleep(0.2)
                    continue
                if dead["State"]["Pid"] != 0:
                    raise RuntimeError("old QEMU process not fenced")
                history.save(root / "fenced-container.json", state(dead))
                time.sleep(5)
                run(["docker", "start", names["primary"]])
                recovered = state(wait_healthy(names["primary"]))
                survivor = state(inspect(names["standby"]))
                if (
                    recovered["state"]["StartedAt"]
                    == initial["primary"]["state"]["StartedAt"]
                    or survivor["state"]["StartedAt"]
                    != initial["standby"]["state"]["StartedAt"]
                    or survivor["state"]["Running"]
                ):
                    raise RuntimeError("recovery or survivor identity invalid")
                history.save(
                    root / "restart-complete.json",
                    {
                        "primary": recovered,
                        "standby": survivor,
                        "completed_ns": time.monotonic_ns(),
                    },
                )
            time.sleep(0.5)
        else:
            raise RuntimeError("continuous recovery controller deadline exceeded")
        history.save(root / "controller-stopped.json", state(current))
        with (root / "controller.log").open("x") as stream:
            subprocess.run(
                ["docker", "logs", container],
                stdout=stream,
                stderr=subprocess.STDOUT,
                check=True,
                timeout=30,
            )
            stream.flush()
            os.fsync(stream.fileno())
        if current["State"]["ExitCode"] != 0 or not (root / "result.json").exists():
            raise RuntimeError(
                "recovery failed; retain VM volumes and all case evidence"
            )
        if source_hashes() != config["source_sha256"]:
            raise RuntimeError("source changed during experiment")
    except BaseException:
        original_error = traceback.format_exc()
        history.save(
            root / "host-failure.json",
            {"passed": False, "error": original_error},
        )
        raise
    finally:
        cleanup_errors = []
        try:
            if container and inspect(container)["State"]["Running"]:
                run(["docker", "stop", "-t", "30", container], timeout=45)
        except BaseException:
            cleanup_errors.append(traceback.format_exc())
        finally:
            try:
                collector.finish()
                history.save(root / "resource-summary.json", resource_summary(root))
                host_cpu = resource.getrusage(resource.RUSAGE_SELF)
                child_cpu = resource.getrusage(resource.RUSAGE_CHILDREN)
                history.save(
                    root / "host-controller-resources.json",
                    {
                        "wall_seconds": time.monotonic() - host_started,
                        "user_cpu_seconds": host_cpu.ru_utime
                        - host_cpu_before.ru_utime,
                        "system_cpu_seconds": host_cpu.ru_stime
                        - host_cpu_before.ru_stime,
                        "reaped_children_user_cpu_seconds": child_cpu.ru_utime
                        - child_cpu_before.ru_utime,
                        "reaped_children_system_cpu_seconds": child_cpu.ru_stime
                        - child_cpu_before.ru_stime,
                        "process_lifetime_peak_rss_bytes": host_cpu.ru_maxrss
                        * (1 if platform.system() == "Darwin" else 1024),
                        "scope": "Host orchestration and resource collection, including its own reaped Docker CLI children. Separate from Docker cgroups; do not add Docker CPU to the same process counters twice. RSS is process-lifetime peak, not heap or whole-host memory.",
                    },
                )
            except BaseException:
                cleanup_errors.append(traceback.format_exc())
            lock.close()
        if cleanup_errors:
            history.save(
                root / "cleanup-failure.json",
                {"errors": cleanup_errors, "original_error": original_error},
            )
            if original_error is None:
                raise RuntimeError(
                    "cleanup/resource finalization failed; see preserved diagnostics"
                )
    if hashlib.sha256((root / "config.json").read_bytes()).hexdigest() != config_sha:
        raise RuntimeError("live configuration changed during the case")
    history.save(
        root / "host-result.json",
        {
            "passed": True,
            "source_sha256": config["source_sha256"],
            "config_sha256": config_sha,
            "result_sha256": hashlib.sha256(
                (root / "result.json").read_bytes()
            ).hexdigest(),
            "availability": availability(root),
        },
    )
    run(["docker", "rm", container])
    print(str(root.relative_to(ROOT)), flush=True)


def fixture_identity():
    values = json.loads(
        run(["docker", "volume", "inspect", PROJECT + "_primary", PROJECT + "_standby"])
    )
    return runtime_admission("volumes", project=PROJECT, volumes=values)


def registered_bases(identity):
    value = reduce_audit(
        "fixture-selection",
        {"mode": "registered-bases", "volumes": identity},
        paths=(ROOT,),
    )
    return {Path(path) for path in value["bases"]}


def register_fixture():
    base = (ROOT / os.environ.get("RESULTS_DIR", "results/manual")).resolve()
    if not base.is_relative_to(ROOT / "results"):
        raise RuntimeError("owned results directory required")
    identity = fixture_identity()
    if base not in registered_bases(identity):
        history.save(
            ROOT / "results" / ("fixture-registration-" + uuid.uuid4().hex + ".json"),
            {
                "volumes": identity,
                "results_base": str(base.relative_to(ROOT)),
                "utc_ns": time.time_ns(),
                "scope": "Registered before legacy mutations. A different RESULTS_DIR at teardown does not bypass current-fixture ACK verification.",
            },
        )


def owned_result(path):
    path = path.resolve(strict=True)
    if not path.is_relative_to(ROOT / "results"):
        raise RuntimeError("owned results path required")
    return path


def file_sha256(path):
    with owned_result(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def native_fences():
    key_path_check()
    code = "import sys,json;sys.path.insert(0,'/opt/lab/app');import archive_verify;print(json.dumps(archive_verify.fences()))"
    return json.loads(
        run(
            COMPOSE
            + [
                "run",
                "--rm",
                "--entrypoint",
                "/opt/venv/bin/python",
                "controller",
                "-c",
                code,
            ],
            timeout=120,
        )
    )


def replay_retirement(suite):
    value = reduce_audit("validate-retirement", paths=(ROOT, suite.absolute()))
    replay_archive(ROOT / value["archive"])
    return value


def validate_retirement(suite):
    value = replay_retirement(suite)
    if fixture_identity() == value["volumes"]:
        native_fences()
    return value


def verify_live_case(path):
    return reduce_audit("verify-live-case", paths=(ROOT, path.absolute()), timeout=900)


def prelaunch_command(action, reference):
    """Rust collects live authority; this adapter only binds its executable."""
    identity = host_archive_identity()
    requested = Path(reference).absolute()
    if not requested.is_relative_to(ROOT) or ".." in requested.parts:
        raise RuntimeError("owned prelaunch evidence required")
    value = json.loads(
        run(
            [
                str(ROOT / ".build/host-archive/release/ducklab-host-archive"),
                "--" + action,
                str(ROOT),
                str(requested.relative_to(ROOT)),
            ],
            timeout=1800,
            env=dict(os.environ, PYTHON=sys.executable),
        )
    )
    if host_archive_identity() != identity:
        raise RuntimeError("Rust prelaunch controller changed")
    if not isinstance(value, dict) or value.get("passed") is not False:
        raise RuntimeError("prelaunch disposition must remain a failed outcome")
    return value


def validate_prelaunch(path):
    return prelaunch_command("validate-prelaunch", path)


def retire_failed_suite(suite):
    suite = suite.absolute()
    evidence = reduce_audit("prepare-retirement", paths=(ROOT, suite))
    suite = owned_result(suite)
    volumes = fixture_identity()
    registrations = [
        path
        for path in (ROOT / "results").glob("fixture-registration-*.json")
        if (value := json.loads(path.read_text()))["volumes"] == volumes
        and owned_result(ROOT / value["results_base"]) == suite.parent
    ]
    if not registrations:
        raise RuntimeError("failed fixture lacks pre-mutation volume registration")
    replay_archive(ROOT / evidence["archive"])
    for identity in run(
        [
            "docker",
            "ps",
            "-q",
            "--filter",
            "label=com.docker.compose.project=" + PROJECT,
        ]
    ).split():
        if (
            inspect(identity)["Config"]["Labels"].get("com.docker.compose.service")
            in CONTROLLER_SERVICES
        ):
            raise RuntimeError("stop active controllers before retiring failed state")
    fences = native_fences()
    evidence["evidence_sha256"].update(
        {str(path.relative_to(ROOT)): file_sha256(path) for path in registrations}
    )
    history.save(
        suite / "retirement.json",
        {
            **evidence,
            "status": "failed-but-archived",
            "passed": False,
            "utc_ns": time.time_ns(),
            "suite": str(suite.relative_to(ROOT)),
            "volumes": volumes,
            "native_fences": fences,
            "registrations": [str(path.relative_to(ROOT)) for path in registrations],
            "scope": "Cleanup of a failed final-render attempt only, after every current-native ACK/body/source-tail is independently exported and replayed. Original suite remains failed. A fresh complete lifecycle must still qualify the changed harness.",
        },
    )
    validate_retirement(suite)


def teardown_guard():
    cleanup_compose_check()
    for identity in run(
        [
            "docker",
            "ps",
            "-aq",
            "--filter",
            "label=com.docker.compose.project=" + PROJECT,
        ]
    ).split():
        container = inspect(identity)
        if (
            container["Config"]["Labels"].get("com.docker.compose.service")
            in CONTROLLER_SERVICES
            and container["State"]["Running"]
        ):
            raise RuntimeError("stop active controllers before deleting lab state")
    request = {
        "mode": "teardown",
        "volumes": fixture_identity(),
        "active_base": os.environ.get("RESULTS_DIR", "results/manual"),
    }
    plan = reduce_audit("fixture-selection", request, paths=(ROOT,))
    for obligation in sorted(plan["obligations"], key=lambda row: row["kind"] == "prelaunch"):
        path = Path(obligation["path"])
        {
            "archive": replay_archive,
            "retirement": validate_retirement,
            "live": verify_live_case,
            "prelaunch": validate_prelaunch,
        }[obligation["kind"]](path)
    if reduce_audit("fixture-selection", request, paths=(ROOT,)) != plan:
        raise RuntimeError("teardown evidence selection changed during verification")


def native_audit_binary():
    binary = ROOT / ".build/recovery-audit/ducklab-history"
    if any(path.is_symlink() for path in (ROOT / ".build", binary.parent, binary)):
        raise RuntimeError("refuse symlinked native archive runner or build parent")
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise RuntimeError("native archive checker missing; run make native-build")
    return binary


def audit_source_sha256():
    digest = hashlib.sha256()
    for name in AUDIT_SOURCES:
        source = hashlib.sha256((ROOT / "recovery-audit" / name).read_bytes()).hexdigest()
        digest.update(f"{name}:{source}\n".encode())
    return digest.hexdigest()


def audit_identity(binary):
    with binary.open("rb") as stream:
        executable = hashlib.file_digest(stream, "sha256").hexdigest()
    return audit_source_sha256(), executable


def replay_archive(root):
    binary = native_audit_binary()
    try:
        result = subprocess.run(
            [str(binary), "replay-archive", str(root.resolve(strict=True))],
            cwd=ROOT,
            check=True,
            text=True,
            capture_output=True,
            timeout=120,
        )
    except subprocess.CalledProcessError as error:
        raise RuntimeError(
            f"native archive replay exited {error.returncode}: {error.stderr[-3000:]}"
        ) from error

    def unique_fields(pairs):
        value = dict(pairs)
        if len(value) != len(pairs):
            raise ValueError("duplicate native archive result fields")
        return value

    value = json.loads(result.stdout, object_pairs_hook=unique_fields)
    expected_scope = "Offline replay only; no native fencing, fixture registration or teardown authorization."
    if (
        not isinstance(value, dict)
        or set(value) != {"passed", "scope", "source_sha256"}
        or value["passed"] is not True
        or value["scope"] != expected_scope
        or result.stderr.strip()
    ):
        raise RuntimeError(
            "native archive checker did not return its exact success contract"
        )
    if value["source_sha256"] != audit_source_sha256():
        raise RuntimeError(
            "native archive checker source content differs; run make native-build"
        )
    return value


def verify_teardown():
    remaining = {}
    for key, command in (
        ("containers", ["docker", "ps", "-aq"]),
        ("volumes", ["docker", "volume", "ls", "-q"]),
        ("networks", ["docker", "network", "ls", "-q"]),
    ):
        remaining[key] = run(
            command + ["--filter", "label=com.docker.compose.project=" + PROJECT]
        ).split()
    remaining["built_image_tag"] = run(
        ["docker", "image", "ls", "-q", "--filter", "reference=duckdb-zfs-lab:dev"]
    ).split()
    remaining["archive_image_tag"] = run(
        [
            "docker",
            "image",
            "ls",
            "-q",
            "--filter",
            "reference=" + ARCHIVE_IMAGE,
        ]
    ).split()
    remaining["passed"] = not any(remaining.values())
    history.save(
        ROOT / "results" / ("teardown-" + uuid.uuid4().hex + ".json"), remaining
    )
    if not remaining["passed"]:
        raise RuntimeError("owned resources remain after cleanup: " + str(remaining))


def archive_runtime_mode():
    mode = os.environ.get("ARCHIVE_RUNTIME", "python")
    if mode not in ("python", "cpp"):
        raise ValueError("ARCHIVE_RUNTIME must be python or cpp")
    return mode


def archive_image_id():
    image = run(
        [
            "docker",
            "image",
            "ls",
            "-q",
            "--no-trunc",
            "--filter",
            "reference=" + ARCHIVE_IMAGE,
        ]
    )
    if (
        image
        and run(
            [
                "docker",
                "image",
                "inspect",
                "--format",
                '{{index .Config.Labels "examples.duckdb.archive-controller"}}',
                image,
            ]
        )
        != "true"
    ):
        raise RuntimeError("refuse to use an unowned archive controller image")
    return image


HOST_ARCHIVE_SOURCES = (
    "Cargo.toml", "Cargo.lock", "build.rs", "src/main.rs", "src/process.rs", "src/workflow.rs", "src/prelaunch.rs", "src/prelaunch-case.json",
)


def host_archive_identity():
    binary = ROOT / ".build/host-archive/release/ducklab-host-archive"
    material = ""
    for name in HOST_ARCHIVE_SOURCES:
        path = ROOT / "host-archive" / name
        if not path.is_file() or any(p.is_symlink() for p in (path, *path.parents)):
            raise RuntimeError("expected unlinked Rust host archive source")
        material += f"{name}:{hashlib.sha256(path.read_bytes()).hexdigest()}\n"
    source = hashlib.sha256(material.encode()).hexdigest()
    if not binary.is_file() or any(p.is_symlink() for p in (binary, *binary.parents)):
        raise RuntimeError("Rust host archive missing; run make host-archive-build")
    with binary.open("rb") as stream:
        before = hashlib.file_digest(stream, "sha256").hexdigest()
    compiled = run([str(binary), "--source-sha256"], timeout=15, env={})
    with binary.open("rb") as stream:
        after = hashlib.file_digest(stream, "sha256").hexdigest()
    if compiled != source or before != after:
        raise RuntimeError(
            "Rust host archive changed or is stale; run make host-archive-build"
        )
    return source, after


def verify_archives():
    key_path_check()
    mode = archive_runtime_mode()  # Guest implementation remains python|cpp.
    host = host_archive_identity()
    audit = audit_identity(native_audit_binary())
    base = ROOT / os.environ.get("RESULTS_DIR", "results/manual")
    if (
        not base.is_relative_to(ROOT / "results")
        or ".." in base.parts
        or any(p.is_symlink() for p in (base, *base.parents))
    ):
        raise RuntimeError("owned unlinked results directory required")
    base.mkdir(parents=True, exist_ok=True)
    root = base / ("archive-controller-" + uuid.uuid4().hex)
    root.mkdir()
    request = {
        "archive_runtime": mode,
        "boot_profile": "legacy" if len(COMPOSE_FILES) == 2 else "native",
        "launch_name": PROJECT + "-archive-" + uuid.uuid4().hex,
        "python": sys.executable,
        "host_binary_sha256": host[1],
        "adapter_sha256": hashlib.sha256(
            (ROOT / "scripts/production.py").read_bytes()
        ).hexdigest(),
        "audit_binary_sha256": audit[1],
        "audit_source_sha256": audit[0],
        "audit_sources": [
            (
                name,
                hashlib.sha256(
                    (ROOT / "recovery-audit" / name).read_bytes()
                ).hexdigest(),
            )
            for name in AUDIT_SOURCES
        ],
    }
    # Rust owns its CLI groups and cleanup. Keep it in a separate session so
    # an outer Make group stop cannot SIGKILL it midway through owned cleanup.
    process = subprocess.Popen(
        [
            str(ROOT / ".build/host-archive/release/ducklab-host-archive"),
            "--run",
            str(ROOT),
            str(root),
        ],
        cwd=ROOT,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        start_new_session=True,
    )
    try:
        output, diagnostic = process.communicate(
            json.dumps(request, allow_nan=False), timeout=5400
        )
    except BaseException as original:
        try:
            process.send_signal(signal.SIGTERM)
        except BaseException as signal_error:
            original.add_note(
                "Could not request Rust archive cleanup: " + repr(signal_error)
            )
        try:
            process.communicate(timeout=600)
        except BaseException as cleanup:
            original.add_note("Rust archive cleanup unresolved: " + repr(cleanup))
            try:
                if any(path.is_symlink() for path in (root, *root.parents)):
                    raise RuntimeError("linked archive case during interruption")
                history.save(
                    root / "host-interruption-unresolved.json",
                    {
                        "passed": False,
                        "error": repr(original),
                        "cleanup_error": repr(cleanup),
                    },
                )
            except BaseException as save_error:
                original.add_note(
                    "Could not retain unresolved host cleanup: " + repr(save_error)
                )
        raise
    if process.returncode:
        raise RuntimeError(
            diagnostic.strip() or "Rust archive controller failed; evidence retained"
        )
    if (
        host_archive_identity() != host
        or audit_identity(native_audit_binary()) != audit
    ):
        raise RuntimeError("archive host or C++ authority changed during verification")
    disposition = json.loads((root / "result.json").read_text())
    if (
        output.strip() != str(root)
        or diagnostic.strip()
        or not isinstance(disposition, dict)
        or set(disposition) != {"passed"}
        or disposition["passed"] is not True
    ):
        raise RuntimeError("Rust archive controller did not publish exact host success")
    print(str(root.relative_to(ROOT)), flush=True)


def full_test():
    key_path_check()
    history_image_preflight("live-controller")
    archive_mode = archive_runtime_mode()
    include_guest_archive = archive_mode == "cpp"
    base = (ROOT / os.environ.get("RESULTS_DIR", "results/manual")).resolve()
    if not base.is_relative_to(ROOT / "results"):
        raise RuntimeError("owned results directory required")
    root = base / ("full-suite-" + uuid.uuid4().hex)
    root.mkdir(parents=True)
    steps = []
    collector = None
    primary = None

    def record_failure(name, original):
        value = {"passed": False, "error": "".join(traceback.format_exception(original))}
        if name == "failure.json":
            value["steps"] = steps
        try:
            history.save(root / name, value)
        except BaseException as evidence_error:
            original.add_note(f"could not preserve {name}: {evidence_error}")

    try:
        config = {
            "source_sha256": source_hashes(include_guest_archive=include_guest_archive),
            "targets": ["disk-test", "crash-test", "replica-test", "verify-archives"],
            "rows": int(os.environ.get("ROWS", "2000000")),
        }
        if include_guest_archive:
            config["archive_runtime"] = archive_mode
        history.save(root / "config.json", config)
        names = {
            "primary": PROJECT + "-primary-1",
            "standby": PROJECT + "-standby-1",
            "controller": "@controllers",
        }
        for role in ("primary", "standby"):
            if not inspect(names[role])["State"]["Running"]:
                raise RuntimeError("full suite requires both provisioned guests")
        collector = Resources(root, names)
        for target in config["targets"]:
            started = time.monotonic_ns()
            with (root / (target + ".log")).open("x") as stream:
                process = subprocess.Popen(
                    ["make", target],
                    cwd=ROOT,
                    stdout=stream,
                    stderr=subprocess.STDOUT,
                    start_new_session=True,
                )
                try:
                    process.wait(timeout=3600)
                except BaseException:
                    os.killpg(process.pid, signal.SIGTERM)
                    try:
                        process.wait(timeout=40)
                    except subprocess.TimeoutExpired:
                        os.killpg(process.pid, signal.SIGKILL)
                        process.wait(timeout=10)
                    for identity in run(
                        [
                            "docker",
                            "ps",
                            "-q",
                            "--filter",
                            "label=com.docker.compose.project=" + PROJECT,
                        ]
                    ).split():
                        container = inspect(identity)
                        if (
                            container["Config"]["Labels"].get(
                                "com.docker.compose.service"
                            )
                            in CONTROLLER_SERVICES
                        ):
                            run(["docker", "stop", "-t", "30", identity], timeout=45)
                    raise
                stream.flush()
                os.fsync(stream.fileno())
            steps.append(
                {
                    "target": target,
                    "wall_ns": time.monotonic_ns() - started,
                    "exit_code": process.returncode,
                }
            )
            history.save(root / (target + ".json"), steps[-1])
            if process.returncode:
                raise RuntimeError("full suite failed: " + target)
    except BaseException as original:
        primary = original
        record_failure("failure.json", original)
        raise
    finally:
        if collector is not None:
            try:
                collector.finish()
                summary = resource_summary(root)
                history.save(root / "resource-summary.json", summary)
                # Preserve collector-finalization failures even if a target failed.
                # Native completion independently rechecks these against raw data.
                if any(
                    summary[role]["observed_cpu_core_seconds"] is None
                    or summary[role]["memory_sampled_max_bytes"] is None
                    for role in ("primary", "standby", "controller")
                ):
                    raise RuntimeError("missing full-suite active-role resource evidence")
            except BaseException as cleanup_error:
                record_failure("finalization-failure.json", cleanup_error)
                if primary is None:
                    raise
                primary.add_note("suite finalization failed: " + str(cleanup_error))
    try:
        sources = source_hashes(include_guest_archive=include_guest_archive)
        completed = reduce_audit(
            "suite-completion",
            {"config": config, "steps": steps, "source_sha256": sources},
            paths=(ROOT, root),
        )
        if source_hashes(include_guest_archive=include_guest_archive) != sources:
            raise RuntimeError("source changed during suite completion")
        history.save(root / "result.json", completed)
    except BaseException as original:
        record_failure("failure.json", original)
        raise
    print(str(root.relative_to(ROOT)), flush=True)


def publish(root):
    root = root.absolute()
    if not root.is_relative_to(ROOT / "results"):
        raise RuntimeError("select an example-owned result directory")
    sources = source_hashes()
    report = reduce_audit(
        "live-publication",
        {"source_sha256": sources},
        paths=(ROOT, root),
        timeout=900,
    )
    if source_hashes() != sources:
        raise RuntimeError("tested sources changed during report qualification")
    report["date_utc"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    path = ROOT / "reports/LIVE_RECOVERY_RESULTS.json"
    temporary = path.with_name(f".{path.name}.{uuid.uuid4().hex}.tmp")
    try:
        history.save(temporary, report)
        temporary.replace(path)
    finally:
        temporary.unlink(missing_ok=True)
    print(path.name)
    return report


if __name__ == "__main__":

    def stopped(*_):
        raise KeyboardInterrupt("stop requested")

    signal.signal(signal.SIGTERM, stopped)
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "action",
        choices=(
            "crash",
            "boot-profile-check",
            "key-path-check",
            "down-preflight",
            "register-fixture",
            "retire-failed-suite",
            "prepare-prelaunch",
            "finalize-prelaunch",
            "validate-prelaunch",
            "full-test",
            "verify-archives",
            "archive-image-id",
            "archive-session-preflight",
            "replay-archive",
            "replay-retirement",
            "teardown-guard",
            "verify-teardown",
            "report",
        ),
    )
    parser.add_argument("case", nargs="?", type=Path)
    parser.add_argument("--archive-service", choices=("controller", "archive-controller"))
    parser.add_argument("--archive-image")
    args = parser.parse_args()
    if args.action == "key-path-check":
        key_path_check()
    elif args.action == "boot-profile-check":
        boot_profile_check()
    elif args.action == "down-preflight":
        down_preflight()
    elif args.action == "crash":
        crash()
    elif args.action == "register-fixture":
        register_fixture()
    elif args.action in ("prepare-prelaunch", "finalize-prelaunch", "validate-prelaunch"):
        if args.case is None:
            parser.error("prelaunch management requires its source/archive/final reference")
        print(json.dumps(prelaunch_command(args.action, args.case)))
    elif args.action == "retire-failed-suite":
        if args.case is None:
            parser.error("retire-failed-suite requires the failed full-suite directory")
        retire_failed_suite(args.case)
    elif args.action == "full-test":
        full_test()
    elif args.action == "verify-archives":
        verify_archives()
    elif args.action == "archive-session-preflight":
        if args.archive_service is None:
            parser.error("archive-session-preflight requires --archive-service")
        key_path_check()
        history_image_preflight(args.archive_service, args.archive_image)
    elif args.action == "archive-image-id":
        print(archive_image_id())
    elif args.action == "replay-archive":
        if args.case is None:
            parser.error("replay-archive requires an owned archive directory")
        print(json.dumps(replay_archive(owned_result(args.case))))
    elif args.action == "replay-retirement":
        if args.case is None:
            parser.error("replay-retirement requires an owned failed full-suite directory")
        print(json.dumps(replay_retirement(args.case)))
    elif args.action == "report":
        if args.case is None:
            parser.error("report requires results/<run>/live/<case>")
        publish(args.case)
    elif args.action == "verify-teardown":
        verify_teardown()
    else:
        teardown_guard()
