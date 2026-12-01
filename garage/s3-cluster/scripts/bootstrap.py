"""Execute the source-pinned plan for five explicit local Garage dependencies."""

import argparse
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import tempfile

SOURCE_ROOT = Path(__file__).resolve().parents[1]
REPO = SOURCE_ROOT.parents[1]
OWNERS = {
    SOURCE_ROOT: "bootstrap.py",
    REPO / "greptimedb/docker-compose-cluster": "garage_bootstrap.py",
    REPO / "greptimedb/kubernetes-operator/dependencies": "garage_bootstrap.py",
    REPO / "postgres/neon/branching-recovery": "garage_bootstrap.py",
    REPO / "postgres/neon/kubernetes-statefulset/dependencies": "garage_bootstrap.py",
}
INPUTS = ("Cargo.toml", "Cargo.lock", "build.rs", "src/main.rs")


def regular(path):
    if not path.is_file() or any(p.is_symlink() for p in (path, *path.parents)):
        raise RuntimeError("Missing or linked bootstrap input: " + str(path))
    return path


def digest(path):
    with regular(path).open("rb") as stream:
        value = hashlib.sha256()
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            value.update(chunk)
        return value.hexdigest()


def identity(root):
    source = SOURCE_ROOT / "bootstrap-control"
    compiled = hashlib.sha256(
        "".join(digest(source / name) for name in INPUTS).encode()
    ).hexdigest()
    binary = root / ".build/garage-bootstrap/debug/garage-bootstrap-plan"
    pin = (compiled, digest(binary))
    actual = subprocess.check_output(
        [binary, "--source-sha256"], text=True, env={}, timeout=10
    ).strip()
    if actual != compiled:
        raise RuntimeError("Stale bootstrap planner; run make build-garage-bootstrap")
    return binary, pin


def configuration(root):
    raw = Path(os.environ.get("GARAGE_CONFIG_DIR", "config/generated"))
    path = raw if raw.is_absolute() else root / raw
    allowed = {root / "config/generated"}
    if root.name == "dependencies":
        allowed.add(root.parent / "config/generated")
    if (
        ".." in path.parts
        or path not in allowed
        or any(p.is_symlink() for p in (path, *path.parents))
        or not path.is_dir()
    ):
        raise RuntimeError("Expected this lab's real generated config directory")
    return path


def publish(marker, peers):
    descriptor, name = tempfile.mkstemp(prefix=".bootstrap-", dir=marker.parent)
    temporary = Path(name)
    try:
        with os.fdopen(descriptor, "w") as stream:
            json.dump({"peers": peers}, stream, indent=2)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.link(temporary, marker)
    finally:
        temporary.unlink()
        descriptor = os.open(marker.parent, os.O_RDONLY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)


@contextmanager
def bootstrap_lock(root):
    path = root / ".build/garage-bootstrap/bootstrap.lock"
    descriptor = os.open(
        path, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600
    )
    try:
        info = os.fstat(descriptor)
        current = path.lstat()
        if (
            not stat.S_ISREG(info.st_mode)
            or info.st_uid != os.getuid()
            or info.st_mode & 0o077
            or (info.st_dev, info.st_ino) != (current.st_dev, current.st_ino)
        ):
            raise RuntimeError("Expected an owned private bootstrap lock")
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield
    finally:
        os.close(descriptor)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", required=True)
    args = parser.parse_args()
    root = Path.cwd().resolve()
    if root not in OWNERS or not re.fullmatch(r"[a-z0-9][a-z0-9_-]*", args.project):
        raise RuntimeError("Run the owning example's bootstrap target")
    entry = root / "scripts" / OWNERS[root]
    if entry.resolve() != Path(__file__).resolve() or any(
        p.is_symlink() for p in entry.parents
    ):
        raise RuntimeError("Bootstrap entry differs from the tracked source")
    binary, before = identity(root)
    with bootstrap_lock(root):
        marker = configuration(root) / "bootstrap.json"
        try:
            marker.lstat()
        except FileNotFoundError:
            retained = None
        else:
            if regular(marker).stat().st_size > 64 * 1024:
                raise RuntimeError("Oversized bootstrap marker")
            retained = json.loads(marker.read_text())
            if not isinstance(retained, dict):
                raise RuntimeError("A present bootstrap marker must be a JSON object")

        compose = [
            "docker",
            "compose",
            "--project-directory",
            str(root),
            "--project-name",
            args.project,
        ]
        identifiers = subprocess.check_output(
            [*compose, "ps", "-aq", "--no-trunc", *(f"garage{i}" for i in range(9))],
            text=True,
            cwd=root,
            timeout=90,
        ).split()
        if (
            len(identifiers) != 9
            or len(set(identifiers)) != 9
            or any(not re.fullmatch(r"[0-9a-f]{64}", value) for value in identifiers)
        ):
            raise RuntimeError("Expected exactly nine immutable Garage container IDs")
        # Project-directory is a Compose selector, not proof of container ownership.
        # Inspect only the identity fields needed here; never collect native Env.
        projection = '{"id":{{json .Id}},"project":{{json (index .Config.Labels "com.docker.compose.project")}},"service":{{json (index .Config.Labels "com.docker.compose.service")}},"root":{{json (index .Config.Labels "com.docker.compose.project.working_dir")}},"running":{{json .State.Running}}}'
        rows = [
            json.loads(line)
            for line in subprocess.check_output(
                ["docker", "inspect", "--format", projection, *identifiers],
                text=True,
                cwd=root,
                timeout=90,
            ).splitlines()
        ]
        selected = {}
        for row in rows:
            service = row["service"]
            if (
                row["id"] not in identifiers
                or row["project"] != args.project
                or row["root"] != str(root)
                or row["running"] is not True
                or service not in {f"garage{i}" for i in range(9)}
                or service in selected
            ):
                raise RuntimeError(
                    "Garage container belongs to another project/checkout or is not running"
                )
            selected[service] = row["id"]
        if len(selected) != 9 or {row["id"] for row in rows} != set(identifiers):
            raise RuntimeError("Incomplete Garage container ownership inspection")

        def cli(node, *command, capture=False):
            return subprocess.run(
                ["docker", "exec", selected[f"garage{node}"], "/garage", *command],
                check=True,
                text=True,
                capture_output=capture,
                timeout=90,
                cwd=root,
            ).stdout

        peers = [cli(i, "node", "id", "-q", capture=True).strip() for i in range(9)]
        result = subprocess.run(
            [binary],
            input=json.dumps({"peers": peers, "marker": retained}),
            text=True,
            capture_output=True,
            check=True,
            env={},
            timeout=10,
        )
        if identity(root)[1] != before:
            raise RuntimeError("Bootstrap planner changed during admission")
        plan = json.loads(result.stdout)
        if plan["fresh"]:
            key, secret = os.environ["S3_ACCESS_KEY"], os.environ["S3_SECRET_KEY"]
            if (
                key != "GK0123456789abcdef01234567"
                or secret != "local-only-object-storage-secret-key"
            ):
                raise RuntimeError(
                    "Bootstrap accepts only the explicit local lab credentials"
                )
            substitutions = {"@access-key": key, "@secret-key": secret}
            for command in plan["actions"]:
                cli(0, *(substitutions.get(value, value) for value in command))
            publish(marker, plan["peers"])
        cli(0, "status")


if __name__ == "__main__":
    main()
