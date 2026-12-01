"""Source-bound project evidence; exact median and native resources stay authoritative."""

import hashlib
import json
import math
import os
from pathlib import Path
import stat
import statistics
import subprocess
import uuid

PROJECT = Path(__file__).absolute().parents[1]
BINARY = PROJECT / ".build/project-report/orders-project-report"
INPUTS = ("CMakeLists.txt", "evidence.hpp", "main.cpp")
CONTROLLERS = (
    "scripts/project_report.py",
    "scripts/resource_report.py",
    "projects/clickhouse-control/scripts/report.py",
    "projects/historical-replay/scripts/report.py",
)


def resource_identity():
    import resource_evidence

    source, binary = resource_evidence.native_identity()
    return dict(
        source_sha256=source,
        binary_sha256=binary,
        bridge_sha256=digest(Path(resource_evidence.__file__).resolve()),
    )


def digest(path):
    if not path.is_file() or path.resolve() != path:
        raise RuntimeError("Expected regular unlinked report tooling")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    source = "".join(digest(PROJECT / "project-report" / name) for name in INPUTS)
    return hashlib.sha256(source.encode()).hexdigest(), digest(BINARY)


def file_stamp(path):
    info = path.lstat()
    if path.resolve() != path or not (
        stat.S_ISDIR(info.st_mode) or stat.S_ISREG(info.st_mode)
    ):
        raise RuntimeError("Linked or nonregular report evidence")
    return [
        info.st_dev,
        info.st_ino,
        info.st_mode,
        info.st_size,
        list(divmod(info.st_mtime_ns, 10**9)),
        list(divmod(info.st_ctime_ns, 10**9)),
    ]


def check_inputs(inputs):
    for name, expected in inputs.items():
        path = Path(name)
        if expected is None:
            if path.exists() or path.is_symlink():
                raise RuntimeError("Report evidence appeared during reduction")
        elif file_stamp(path) != expected:
            raise RuntimeError("Report evidence changed during reduction")


def finish_timings(value):
    values = sorted(value.pop("_orders_timing_values"))
    historical = value.pop("historical")
    if not values:
        return None
    if any(type(item) not in (int, float) or not math.isfinite(item) for item in values):
        raise ValueError("Expected finite numeric timing")
    size = len(values)
    value.update(
        {
            "count" if historical else "n": size,
            "p50_ms": statistics.median(values),
            "p95_ms": values[math.ceil(0.95 * size) - 1],
            "p99_ms": values[math.ceil(0.99 * size) - 1],
            "max_ms": max(values),
        }
    )
    if historical:
        value["scope"] = "diagnostic single trial; nearest-rank percentiles; maxima retained"
    return value


class ReportEvidence:
    def __init__(self, root=PROJECT):
        self.root = Path(root).absolute()
        if self.root.resolve() != self.root:
            raise RuntimeError("Report root requires physical ancestry")
        self.controllers = {
            name: digest(PROJECT / name) for name in CONTROLLERS
        }
        self.project_sources = None
        self.resource_pin = resource_identity()
        try:
            self.pin = identity()
        except OSError as error:
            raise RuntimeError(
                "Run make build-project-report before reporting"
            ) from error
        compiled = subprocess.check_output(
            [BINARY, "--source-sha256"], env={}, text=True, timeout=15
        ).strip()
        if compiled != self.pin[0] or identity() != self.pin:
            raise RuntimeError("Stale report checker; run make build-project-report")

    def check(self, mode):
        if identity() != self.pin:
            raise RuntimeError("Report checker changed before reduction")
        args = [BINARY, mode, self.root]
        result = subprocess.run(
            args,
            env={},
            text=True,
            capture_output=True,
            timeout=120,
        )
        if result.returncode:
            raise RuntimeError(result.stderr.strip() or "Native report refused")
        if identity() != self.pin:
            raise RuntimeError("Report checker changed during reduction")
        answer = json.loads(result.stdout)
        if set(answer) != {"source_sha256", "value", "inputs"} or answer["source_sha256"] != self.pin[0]:
            raise RuntimeError("Unexpected native project report contract")
        return answer

    def provenance(self):
        current = {name: digest(PROJECT / name) for name in CONTROLLERS}
        if current != self.controllers:
            raise RuntimeError("Report transport changed during reduction")
        if resource_identity() != self.resource_pin:
            raise RuntimeError("Native resource reducer changed during report")
        if self.project_sources is not None:
            root, expected = self.project_sources
            if source_manifest(root) != expected:
                raise RuntimeError("Project source inventory changed during report")
        return dict(
            source_sha256=self.pin[0],
            binary_sha256=self.pin[1],
            controllers_sha256=current,
            resource_reducer=self.resource_pin,
        )


def sync(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def publish(root, value, inputs, checker):
    root = Path(root).absolute()
    build = root / ".build"
    target = build / "qualification.json"
    for path in (root, build, target):
        if any(parent.is_symlink() for parent in (path, *path.parents)):
            raise RuntimeError("Refuse linked report publication ancestry")
    build.mkdir(exist_ok=True)
    if target.exists() and not target.is_file():
        raise RuntimeError("Expected regular generated report")
    directory = os.open(build, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    temporary = ".qualification-" + uuid.uuid4().hex
    try:
        fd = os.open(
            temporary,
            os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW,
            0o600,
            dir_fd=directory,
        )
        with os.fdopen(fd, "w") as stream:
            json.dump(value, stream, indent=2, allow_nan=False)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        check_inputs(inputs)
        checker.provenance()
        if identity() != checker.pin:
            raise RuntimeError("Report checker changed before publication")
        anchor = os.fstat(directory)
        current = build.lstat()
        if build.resolve() != build or (anchor.st_dev, anchor.st_ino) != (
            current.st_dev,
            current.st_ino,
        ):
            raise RuntimeError("Report publication directory changed")
        try:
            current_target = os.stat(
                target.name, dir_fd=directory, follow_symlinks=False
            )
        except FileNotFoundError:
            pass
        else:
            if not stat.S_ISREG(current_target.st_mode):
                raise RuntimeError("Expected regular generated report")
        os.replace(temporary, target.name, src_dir_fd=directory, dst_dir_fd=directory)
        os.fsync(directory)
        sync(root)
    finally:
        try:
            os.unlink(temporary, dir_fd=directory)
        except FileNotFoundError:
            pass
        finally:
            os.close(directory)
    return target


def source_manifest(root):
    return {
        str(path.relative_to(root)): digest(path)
        for path in root.rglob("*")
        if path.is_file()
        and not any(part in ("results", ".build", "__pycache__", "reports")
                    for part in path.relative_to(root).parts)
    }


def report(root, limitations):
    root = Path(root).absolute()
    if root.parent != PROJECT / "projects" or root.name not in ("clickhouse-control", "historical-replay"):
        raise RuntimeError("Expected an owned report project")
    checker = ReportEvidence()
    historical = root.name == "historical-replay"
    sources = source_manifest(root) if historical else None
    if historical:
        checker.project_sources = (root, sources)
    answer = checker.check(root.name)
    value = answer["value"]
    import resource_report

    resources = []
    for name in value.pop("_resource_paths"):
        path = PROJECT / name
        reduced = resource_report.reduce(path)
        reduced["evidence"] = str(path.relative_to(root))
        resources.append(reduced)
    value["resources"] = resources
    for phase in value["phases"]:
        if historical:
            phase["source_ack_transactions"] = finish_timings(phase["source_ack_transactions"])
            phase["warm_historical_reads"] = {
                table: finish_timings(timing)
                for table, timing in phase["warm_historical_reads"].items()
            }
        else:
            phase["witness_ack_latency"] = finish_timings(phase["witness_ack_latency"])
            if "live_query_latency" in phase:
                phase["live_query_latency"] = finish_timings(phase["live_query_latency"])
            phase["query_trials"] = [finish_timings(trial) for trial in phase["query_trials"]]
    if historical:
        if source_manifest(root) != sources:
            raise RuntimeError("Project source inventory changed during report")
        value["source_files_sha256"] = sources
    value["limitations"] = limitations
    value["native_reporter"] = checker.provenance()
    return publish(root, value, answer["inputs"], checker)
