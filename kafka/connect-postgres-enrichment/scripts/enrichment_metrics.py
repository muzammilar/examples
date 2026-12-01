"""Docker-native cumulative CPU and sampled memory; no host-wide monitoring."""

import gzip
import http.client
import json
import os
from pathlib import Path
import socket
import subprocess
import threading
import time
import urllib.parse

import enrichment_lab as lab
import order_report
import retained_history


class DockerHTTP(http.client.HTTPConnection):
    def __init__(self, path):
        super().__init__("localhost", timeout=10)
        self.path = path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(self.path)


def storage_snapshot(*, expected_sha=None):
    """Capture owned mounts serially; native admission fences each du result."""

    def capture(row):
        labels = row["Config"]["Labels"]
        return {
            "Id": row["Id"],
            "Config": {
                "Labels": {
                    key: labels[key]
                    for key in (
                        "com.docker.compose.project",
                        "com.docker.compose.service",
                        "com.docker.compose.project.working_dir",
                    )
                }
            },
            "State": {key: row["State"][key] for key in ("StartedAt", "Running")},
            "Mounts": row["Mounts"],
        }

    before = {role: capture(lab.service(role)) for role in lab.BASE}
    facts = {"root": str(lab.ROOT), "before": before}
    plan = retained_history.health("storage-plan", expected_sha=expected_sha, **facts)
    after, outputs = {}, {}
    for role in lab.BASE:
        entry = plan.get(role)
        if entry and entry["running"]:
            identity = before[role]["Id"]
            outputs[role] = lab.call(
                ["docker", "exec", identity, "du", "-sk", *entry["paths"]], timeout=20
            )
            after[role] = capture(lab.inspect(identity))
    rows = retained_history.health(
        "storage", expected_sha=expected_sha, after=after, outputs=outputs, **facts
    )
    return {
        "time": time.time(),
        "roles": rows,
        "scope": "du allocated KiB converted to bytes; persistent owned mounts, not shared filesystem capacity. Phase snapshots can miss a transient peak.",
    }


class Recorder:
    def __init__(self, root):
        endpoint = (
            os.environ.get("DOCKER_HOST")
            or json.loads(lab.call(["docker", "context", "inspect"]))[0]["Endpoints"][
                "docker"
            ]["Host"]
        )
        parsed = urllib.parse.urlparse(endpoint)
        if parsed.scheme != "unix":
            raise RuntimeError(
                "resource recorder requires the active local Unix Docker API"
            )
        self.socket = urllib.parse.unquote(parsed.path)
        self.path = root / "resources.jsonl.gz"
        self.stop_event = threading.Event()
        self.error = None
        self.thread = threading.Thread(target=self.run, name="docker-resource-recorder")

    def get(self, route, *, missing=False):
        connection = DockerHTTP(self.socket)
        try:
            connection.request("GET", route)
            response = connection.getresponse()
            if response.status == 404 and missing:
                return None
            if response.status != 200:
                raise RuntimeError(f"Docker stats HTTP {response.status}")
            return json.load(response)
        finally:
            connection.close()

    def start(self):
        self.thread.start()

    def check(self):
        if self.error:
            raise RuntimeError("resource recorder failed") from self.error

    def run(self):
        try:
            with (
                self.path.open("xb") as fd,
                gzip.GzipFile(fileobj=fd, mode="wb", compresslevel=1) as stream,
            ):
                first = True
                while True:
                    start = time.monotonic()
                    filters = urllib.parse.quote(
                        json.dumps(
                            {"label": ["com.docker.compose.project=" + lab.PROJECT]}
                        )
                    )
                    rows = self.get("/containers/json?all=true&filters=" + filters)
                    for row in rows:
                        identity = row["Id"]
                        before = self.get(
                            "/containers/" + identity + "/json", missing=True
                        )
                        if before is None:
                            continue
                        if before["Config"]["Labels"].get(
                            "com.docker.compose.project.working_dir"
                        ) != str(lab.ROOT):
                            raise RuntimeError("unowned statistics target")
                        if not before["State"]["Running"]:
                            continue
                        stats = self.get(
                            "/containers/"
                            + identity
                            + "/stats?stream=false&one-shot=true"
                        )
                        after = self.get(
                            "/containers/" + identity + "/json", missing=True
                        )
                        if after is None:
                            continue
                        if (
                            before["State"]["StartedAt"] != after["State"]["StartedAt"]
                            or not after["State"]["Running"]
                        ):
                            continue
                        event = {
                            "time": time.time(),
                            "id": identity,
                            "start": before["State"]["StartedAt"],
                            "initial": first,
                            "role": before["Config"]["Labels"][
                                "com.docker.compose.service"
                            ],
                            "stats": stats,
                            "cpu_limit_cores": before["HostConfig"].get("NanoCpus", 0)
                            / 1e9,
                        }
                        stream.write((json.dumps(event) + "\n").encode())
                    stream.flush()
                    fd.flush()
                    os.fsync(fd.fileno())
                    first = False
                    if self.stop_event.wait(max(0, 5 - (time.monotonic() - start))):
                        break
        except Exception as error:
            self.error = error

    def stop(self):
        self.stop_event.set()
        self.thread.join(timeout=45)
        if self.thread.is_alive():
            raise RuntimeError("statistics thread did not stop")
        self.check()


def summarize(path, *, expected_sha=None):
    """Replay saved Docker epochs with the source-bound example-owned reducer."""
    binary, digest = order_report.require_reporter()
    if expected_sha is not None and digest != expected_sha:
        raise RuntimeError("order history reporter changed during the experiment")
    completed = subprocess.run(
        [str(binary), "--docker-resources", str(Path(path).absolute())],
        text=True, capture_output=True, env={}, timeout=300,
    )
    if completed.returncode:
        raise RuntimeError(completed.stderr.strip() or "Docker resource reduction failed")
    if order_report.require_reporter()[1] != digest:
        raise RuntimeError("order history reporter changed while reading resources")
    return json.loads(completed.stdout)
