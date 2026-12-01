"""Source-bound offline Lakehouse evidence; exact statistical means stay Python."""

import hashlib
import json
import os
from pathlib import Path
import stat
import statistics
import subprocess
import uuid

PROJECT = Path(__file__).absolute().parents[1]
BINARY = PROJECT / ".build/report-evidence/lake-report-evidence"
INPUTS = ("CMakeLists.txt", "evidence.hpp", "main.cpp", "resources.cpp")
CONTROLLERS = ("curate.py", "resource_report.py", "report_evidence.py")


def digest(path):
    if not path.is_file() or path.resolve() != path:
        raise RuntimeError("Expected regular unlinked report tooling")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    source = "".join(digest(PROJECT / "report-evidence" / name) for name in INPUTS)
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


def finish_resources(value):
    memory = value.pop("_memory_samples")
    cpu = value.pop("_cpu_samples")
    value["sampled_aggregate_memory_mean_bytes"] = (
        statistics.mean(memory) if memory else None
    )
    value["sampled_cpu_mean_percent_one_core_100"] = (
        statistics.mean(cpu) if cpu else None
    )
    return value


class ReportEvidence:
    def __init__(self, root=PROJECT):
        self.root = Path(root).absolute()
        if self.root.resolve() != self.root:
            raise RuntimeError("Report root requires physical ancestry")
        self.controllers = {
            name: digest(PROJECT / "scripts" / name) for name in CONTROLLERS
        }
        try:
            self.pin = identity()
        except OSError as error:
            raise RuntimeError(
                "Run make build-report-evidence before reporting"
            ) from error
        compiled = subprocess.check_output(
            [BINARY, "--source-sha256"], env={}, text=True, timeout=15
        ).strip()
        if compiled != self.pin[0] or identity() != self.pin:
            raise RuntimeError("Stale report checker; run make build-report-evidence")

    def check(self, mode, path=None, **request):
        if identity() != self.pin:
            raise RuntimeError("Report checker changed before reduction")
        args = [BINARY, mode, self.root]
        if path is not None:
            args.append(Path(path).absolute())
        result = subprocess.run(
            args,
            input=json.dumps(request, allow_nan=False) if request else None,
            env={},
            text=True,
            capture_output=True,
            timeout=120,
        )
        if result.returncode:
            raise RuntimeError(result.stderr.strip() or "Native report refused")
        if identity() != self.pin:
            raise RuntimeError("Report checker changed during reduction")
        return json.loads(result.stdout)

    def provenance(self):
        current = {name: digest(PROJECT / "scripts" / name) for name in CONTROLLERS}
        if current != self.controllers:
            raise RuntimeError("Report transport changed during reduction")
        return dict(
            source_sha256=self.pin[0],
            binary_sha256=self.pin[1],
            controllers_sha256=current,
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
