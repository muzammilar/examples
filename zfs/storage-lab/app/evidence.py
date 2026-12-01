"""Example-owned histories; never overwrite a prior test or recycle unarchived data."""

import hashlib
import heapq
import json
from pathlib import Path
import stat
import os
import shlex
import statistics
import shutil
import math
import subprocess
import threading
import time
import uuid


def save(path, value):
    with path.open("x") as stream:
        json.dump(value, stream, indent=2)
        stream.write("\n")
        stream.flush()
        os.fsync(stream.fileno())
    descriptor = os.open(path.parent, os.O_RDONLY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


class Reader:
    def __init__(self, node, filename, expected, root, ssh_args, ssh):
        self.node, self.root, self.ssh_args, self.ssh = node, root, ssh_args, ssh
        self.control = "/run/zfslab-reader-" + uuid.uuid4().hex
        self.records, self.error, self.stopped = [], None, False
        self.phase("baseline")
        command = "/opt/zfslab/zfs-observe read "
        command += shlex.join([filename, json.dumps(expected), self.control])
        self.errors = (root / "reader.stderr").open("x")
        self.process = subprocess.Popen(
            ssh_args(node, command),
            stdout=subprocess.PIPE,
            stderr=self.errors,
            text=True,
        )
        self.thread = threading.Thread(target=self.collect, daemon=True)
        self.thread.start()

    def collect(self):
        try:
            with (self.root / "reader.jsonl").open("x") as output:
                for line in self.process.stdout:
                    value = json.loads(line)
                    value["received_ns"] = time.time_ns()
                    output.write(json.dumps(value) + "\n")
                    output.flush()
                    os.fsync(output.fileno())
                    self.records.append(value)
        except Exception as exception:
            self.error = exception

    def phase(self, name):
        self.ssh(
            self.node,
            "printf %s " + shlex.quote(name) + " > " + self.control + ".phase",
        )

    def progress(self, phase, timeout=30):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.error:
                raise RuntimeError("reader journal failed") from self.error
            if self.process.poll() is not None:
                raise RuntimeError("independent reader exited before recovery finished")
            if any(row.get("result") in ("fail", "mismatch") for row in self.records):
                raise RuntimeError("immutable reader observed failed or incorrect data")
            if any(
                row.get("phase_start") == row.get("phase_end") == phase
                and row.get("result") == "ok"
                for row in self.records
            ):
                return
            time.sleep(0.05)
        raise RuntimeError("no successful independent read during " + phase)

    def wait_overlap(self, started_ns, ended_ns, timeout=15):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if reads_within(self.records, started_ns, ended_ns):
                return
            if self.error:
                raise RuntimeError("reader journal failed") from self.error
            # This stream is ordered: once a later invocation is durable there
            # cannot still be an earlier in-window result waiting in transport.
            if any(
                r.get("kind") == "read" and r["started_monotonic_ns"] >= ended_ns
                for r in self.records
            ):
                break
            if self.process.poll() is not None:
                raise RuntimeError("reader exited before overlap evidence was flushed")
            time.sleep(0.05)
        raise RuntimeError(
            "no complete independent read inside native replacement interval"
        )

    def stop(self):
        if self.stopped:
            return
        self.ssh(self.node, "touch " + self.control + ".stop")
        try:
            self.process.wait(timeout=30)
        except subprocess.TimeoutExpired:
            self.process.terminate()
            self.process.wait(timeout=15)
            raise RuntimeError("independent reader did not stop")
        finally:
            self.thread.join(5)
            self.errors.close()
        self.stopped = True
        if self.thread.is_alive() or self.error or self.process.returncode:
            raise RuntimeError("reader failed to flush its history") from self.error
        if not self.records or self.records[-1].get("kind") != "reader-stopped":
            raise RuntimeError("reader termination was not acknowledged")
        if any(row.get("result") in ("fail", "mismatch") for row in self.records):
            raise RuntimeError("immutable reader observed failed or incorrect data")


def reads_within(records, started_ns, ended_ns):
    return [
        r
        for r in records
        if r.get("kind") == "read"
        and r.get("result") == "ok"
        and started_ns
        <= r["started_monotonic_ns"]
        <= r["ended_monotonic_ns"]
        <= ended_ns
    ]


OBSERVER_INPUTS = (
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "src/main.rs",
    "src/evidence.rs",
)


def observer_identity():
    app = Path(__file__).absolute().parent
    binary = (
        Path("/opt/lab/bin/zfs-observe")
        if app == Path("/opt/lab/app")
        else app.parent / ".build/zfs-observe/debug/zfs-observe"
    )

    def digest(path):
        def identity():
            value = path.lstat()
            if not stat.S_ISREG(value.st_mode) or any(
                p.is_symlink() for p in path.parents
            ):
                raise RuntimeError("Expected unlinked observer source/binary")
            return (
                value.st_dev,
                value.st_ino,
                value.st_size,
                value.st_mtime_ns,
                value.st_ctime_ns,
            )

        before = identity()
        value = hashlib.sha256(path.read_bytes()).hexdigest()
        if identity() != before:
            raise RuntimeError("Observer source/binary changed while hashing")
        return value

    material = "".join(digest(app / "zfs-observe" / name) for name in OBSERVER_INPUTS)
    return binary, hashlib.sha256(material.encode()).hexdigest(), digest(binary)


def require_observer():
    try:
        before = observer_identity()
    except FileNotFoundError as error:
        raise RuntimeError(
            "Build the local observer with make build-observer"
        ) from error
    compiled = subprocess.check_output(
        [before[0], "--source-sha256"], env={}, text=True, timeout=15
    ).strip()
    if compiled != before[1] or observer_identity() != before:
        raise RuntimeError("Observer is stale; rebuild it before evidence admission")
    return before


def _native_evidence(operation, *, timeout=30, **fields):
    before = require_observer()
    output = subprocess.check_output(
        [before[0], "evidence"],
        input=json.dumps({"operation": operation, **fields}),
        env={},
        text=True,
        timeout=timeout,
    )
    if observer_identity() != before:
        raise RuntimeError("Observer changed during evidence admission")
    return json.loads(output)


def summarize_reads(records):
    output, chunk, chunk_bytes = {}, [], 0

    def reduce_chunk():
        for name, partial in _native_evidence("read-summary", records=chunk).items():
            phase = output.setdefault(
                name, {"ok": 0, "fail": 0, "mismatch": 0, "chunks": []}
            )
            for key in ("ok", "fail", "mismatch"):
                phase[key] += partial[key]
            phase["chunks"].append(partial["elapsed_ns"])

    for record in records:
        if record.get("kind") != "read":
            continue
        projected = {key: record[key] for key in ("phase_start", "phase_end")}
        if projected["phase_start"] == projected["phase_end"]:
            projected["result"] = record["result"]
            if record["result"] == "ok":
                projected["elapsed_ns"] = record["elapsed_ns"]
        size = len(json.dumps(projected).encode()) + 2
        if size > 1024**2:
            raise RuntimeError("Reader phase sample exceeds 1 MiB")
        if chunk and chunk_bytes + size > 1024**2:
            reduce_chunk()
            chunk, chunk_bytes = [], 0
        chunk.append(projected)
        chunk_bytes += size
    if chunk or not output:
        reduce_chunk()
    for phase in output.values():
        # Native buckets are sorted integers. Merge before Python's exact
        # int/float division and statistics ratio rounding, independent of chunks.
        values = [elapsed / 1e6 for elapsed in heapq.merge(*phase.pop("chunks"))]
        phase.update(
            {
                "mean_ms": statistics.mean(values) if values else None,
                "p50_ms": statistics.median(values) if values else None,
                "p99_ms": values[math.ceil(len(values) * 0.99) - 1] if values else None,
                "scope": "Complete 64 MiB SHA256 read, including hashing; shared guest monotonic clock bounds native-action overlap. Small-sample p99 is effectively maximum.",
            }
        )
    return {name: output[name] for name in sorted(output)}


def stream_complete(completed, size, expected_snapshots=()):
    # Native admission checks zero-exit checksum diagnostics, byte count, ordinary
    # BEGIN/END balance and each compound package's extra conclusion END.
    return _native_evidence(
        "stream",
        exit_code=completed.returncode,
        stderr_present=bool(completed.stderr),
        stdout=completed.stdout.decode(errors="replace"),
        size=size,
        expected_snapshots=list(expected_snapshots),
    )


def archive_pool(node, results, ssh_args, ssh):
    """Export a native recursive snapshot before replacing an existing lab pool."""
    results = Path(results).absolute()
    archives = results / "pool-archives"
    if any(path.is_symlink() for path in (archives, *archives.parents)):
        raise RuntimeError("Refuse linked pool archive results")
    # A previously exported owned pool is imported without mounting its datasets.
    ssh(
        node,
        "if test -f /var/lib/zfslab-exported; then zpool import -N -d /dev/disk/by-id zfslab; rm /var/lib/zfslab-exported; fi",
    )
    names = ssh(node, "zpool list -H -o name").splitlines()
    if "zfslab" not in names:
        return None
    ssh(
        node,
        "if pgrep -x fio >/dev/null; then echo 'fio remains active' >&2; exit 11; fi; "
        "if pgrep -f '^(/opt/zfslab/zfs-observe|python3 /opt/zfslab/observe.py) read ' >/dev/null; "
        "then echo 'reader remains active' >&2; exit 12; fi; "
        'for ds in $(zfs list -H -r -t filesystem -o name zfslab); do zfs set readonly=on "$ds"; done; zpool sync zfslab',
    )
    if shutil.disk_usage(results).free < 4 * 1024**3:
        raise RuntimeError(
            "need at least 4 GiB free before native pool archival; existing storage preserved"
        )
    root = archives / uuid.uuid4().hex
    root.mkdir(parents=True)

    def save_archive(name, value):
        if root.resolve() != root:
            raise RuntimeError("pool archive ancestry changed; preserve existing pool")
        save(root / name, value)

    snapshot = "evidence_" + root.name
    ssh(node, "zfs snapshot -r zfslab@" + snapshot)
    expected = [
        name
        for name in ssh(node, "zfs list -H -r -t snapshot -o name zfslab").splitlines()
        if name.endswith("@" + snapshot)
    ]
    if not expected:
        raise RuntimeError(
            "native recursive snapshot inventory is empty; preserve original pool"
        )

    def identity(value):
        if not stat.S_ISREG(value.st_mode):
            raise RuntimeError("pool archive is not a regular file")
        return (
            value.st_dev,
            value.st_ino,
            value.st_size,
            *divmod(value.st_mtime_ns, 10**9),
            *divmod(value.st_ctime_ns, 10**9),
        )

    stream_path = root / "pool.zfs"
    with stream_path.open("xb") as output:
        completed = subprocess.run(
            ssh_args(node, "zfs send -R zfslab@" + snapshot),
            stdout=output,
            stderr=subprocess.PIPE,
            timeout=600,
            check=False,
        )
        output.flush()
        os.fsync(output.fileno())
        written_identity = identity(os.fstat(output.fileno()))
    if completed.returncode or completed.stderr:
        save_archive(
            "failure.json",
            {"stage": "send", "error": completed.stderr.decode(errors="replace")},
        )
        raise RuntimeError("pool archive failed; existing pool must remain intact")
    checked = None
    try:
        # Never follow a replacement link or block opening a replacement FIFO.
        descriptor = os.open(stream_path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(descriptor, "rb") as stream:

            def unchanged():
                if (
                    identity(os.fstat(stream.fileno())) != written_identity
                    or identity(stream_path.lstat()) != written_identity
                    or stream_path.resolve() != stream_path
                ):
                    raise RuntimeError("pool archive identity changed")

            unchanged()
            checked = subprocess.run(
                ssh_args(node, "zstream dump"),
                stdin=stream,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                timeout=600,
                check=False,
            )
            unchanged()
            proof = _native_evidence(
                "archive-proof",
                timeout=600,
                path=str(stream_path),
                identity=written_identity,
                node=node,
                exit_code=checked.returncode,
                stderr_present=bool(checked.stderr),
                stdout=checked.stdout.decode(errors="replace"),
                expected_snapshots=expected,
            )
            unchanged()
    except Exception as error:
        save_archive(
            "failure.json",
            {
                "stage": "native-stream-admission",
                "error": repr(error),
                "stdout": checked.stdout.decode(errors="replace") if checked else "",
                "native_stream_check_exit_code": (
                    checked.returncode if checked else None
                ),
                "expected_dataset_snapshots": expected,
            },
        )
        raise RuntimeError(
            "pool archive admission failed; preserve existing pool"
        ) from error
    if proof is None:
        save_archive(
            "failure.json",
            {
                "stage": "native-stream-check",
                "error": checked.stderr.decode(errors="replace"),
                "stdout": checked.stdout.decode(errors="replace"),
                "exit_code": checked.returncode,
                "expected_dataset_snapshots": expected,
            },
        )
        raise RuntimeError("pool archive did not pass native checksum verification")
    save_archive("verified.json", proof)
    return proof
