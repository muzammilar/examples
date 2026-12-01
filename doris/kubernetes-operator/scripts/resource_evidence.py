"""Source-bound offline kubelet/native resource reduction for this example."""

import hashlib
import json
from pathlib import Path
import stat
import statistics
import subprocess

ROOT = Path(__file__).absolute().parents[1]
SOURCE = ROOT / "resource-report"
BINARY = ROOT / ".build/resource-report/doris-operator-resources"
INPUTS = (
    "CMakeLists.txt",
    "main.cpp",
    "topology.cpp",
    "recovery.cpp",
    "curation.cpp",
    "curation.hpp",
)


def regular(path):
    value = path.lstat()
    if not stat.S_ISREG(value.st_mode) or any(p.is_symlink() for p in path.parents):
        raise RuntimeError("Expected unlinked regular resource evidence: " + str(path))
    return (
        value.st_dev,
        value.st_ino,
        value.st_size,
        value.st_mtime_ns,
        value.st_ctime_ns,
    )


def digest(path):
    before = regular(path)
    value = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(2**20), b""):
            value.update(block)
    if regular(path) != before:
        raise RuntimeError("Resource input changed while hashing")
    return value.hexdigest()


def identity():
    material = "".join(digest(SOURCE / name) for name in INPUTS)
    return hashlib.sha256(material.encode()).hexdigest(), digest(BINARY)


def inputs(mode, path):
    if mode == "history":
        return {str(path): regular(path)}
    if mode != "native":
        raise ValueError("Unknown resource mode")
    if not path.is_dir() or any(p.is_symlink() for p in (path, *path.parents)):
        raise RuntimeError("Expected unlinked native resource directory")
    return {
        str(p): regular(p)
        for p in sorted([*path.glob("*-disk.txt"), *path.glob("*-cgroup.txt")])
    }


class ResourceEvidence:
    def __init__(self):
        try:
            self.pin = identity()
        except FileNotFoundError as error:
            raise RuntimeError(
                "Run make build-resource-report before reporting"
            ) from error
        compiled = subprocess.check_output(
            [BINARY, "--source-sha256"], env={}, text=True, timeout=15
        ).strip()
        if compiled != self.pin[0] or identity() != self.pin:
            raise RuntimeError(
                "Stale resource reporter; run make build-resource-report"
            )

    def curate(self, tested_at, root=ROOT):
        def snapshot():
            paths = [
                root / "config/upstream.json",
                root / ".build/source-inventory.json",
                root / "results/docker-environment.json",
            ]
            for path in (root / "results").iterdir():
                if path.name.startswith(
                    ("native-", "verify-", "backend-recovery-", "operator-recovery-")
                ):
                    if path.is_symlink():
                        raise RuntimeError("Linked report candidate")
                    paths.extend(path.iterdir() if path.is_dir() else [path])
                elif path.name.startswith("resources-") and path.name.endswith(
                    ".jsonl"
                ):
                    paths.append(path)
            return {
                str(p): (regular(p), digest(p))
                for p in paths
                if p.is_file() or p.is_symlink()
            }

        if identity() != self.pin:
            raise RuntimeError("Resource reporter changed before curation")
        before = snapshot()
        result = subprocess.run(
            [BINARY, "curate", root, tested_at],
            env={},
            text=True,
            capture_output=True,
            timeout=120,
        )
        if identity() != self.pin or snapshot() != before:
            raise RuntimeError("Report evidence or reporter changed during curation")
        if result.returncode:
            raise RuntimeError(result.stderr.strip() or "Native report curation failed")
        report = json.loads(result.stdout)
        for history in report["resource_histories"]:
            self.finish_history(history)
        return report

    @staticmethod
    def finish_history(value):
        for actor in value["actors"]:
            rates = actor.pop("cpu_interval_rates")
            # Preserve statistics.mean's exact float-rational rounding.
            actor["sampled_cpu_mean_pct_one_core"] = (
                statistics.mean(rates) if rates else None
            )

    def topology(self, request):
        return self.verify("topology", request)

    def recovery(self, mode, **facts):
        return self.verify("recovery", dict(mode=mode, **facts))

    def verify(self, command, request):
        if identity() != self.pin:
            raise RuntimeError("Doris verifier changed during evidence capture")
        result = subprocess.run(
            [BINARY, command],
            input=json.dumps(request, allow_nan=False),
            env={},
            text=True,
            capture_output=True,
            timeout=30,
        )
        if result.returncode:
            raise ValueError(
                result.stderr.strip() or "Native Doris verification failed"
            )
        if identity() != self.pin:
            raise RuntimeError("Doris verifier changed during evidence verification")
        return json.loads(result.stdout)

    def check(self, mode, path):
        if identity() != self.pin:
            raise RuntimeError("Resource reporter changed during curation")
        path = path.absolute()
        before = inputs(mode, path)
        result = subprocess.run(
            [BINARY, mode, ROOT, path],
            env={},
            text=True,
            capture_output=True,
            timeout=120,
        )
        if result.returncode:
            raise RuntimeError(
                result.stderr.strip() or "Native resource reduction failed"
            )
        if identity() != self.pin or inputs(mode, path) != before:
            raise RuntimeError("Resource evidence or reporter changed during reduction")
        value = json.loads(result.stdout)
        if mode == "history":
            self.finish_history(value)
        return value
