"""Disposable Unix API + foreground controller; never contacts Docker."""

from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler
import json
import os
from pathlib import Path
import shutil
import signal
import socketserver
import subprocess
import tempfile
import threading
import time
import unittest
from urllib.parse import parse_qs, urlsplit

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "scripts/resource-observer"
BINARY = ROOT / ".build/resource-observer/debug/comparison-resource-observer"
REPORTER = ROOT / ".build/comparison-report/debug/greptime-victoria-comparison-report"
INPUTS = ("Cargo.toml", "Cargo.lock", "build.rs", "src/main.rs", "src/docker.rs")
PROJECT = "obs-greptime-victoria-single"
ID = "a" * 64


class Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True


@unittest.skipUnless(
    BINARY.is_file() or os.getenv("COMPARISON_OBSERVER_REQUIRED"),
    "Build resource observer first",
)
class ResourceObserver(unittest.TestCase):
    @contextmanager
    def fixture(
        self,
        *,
        status=0,
        listing_error=False,
        foreign=False,
        restart=False,
        takeover=False,
        tamper=False,
        oversized=False,
        stalled=False,
        version_status=200,
    ):
        # Short /tmp names stay below Darwin's sockaddr_un path limit.
        with tempfile.TemporaryDirectory(
            prefix="gv-observer-", dir="/private/tmp"
        ) as temporary:
            root = Path(temporary).resolve()
            (root / "scripts").mkdir()
            (root / "scripts/control.py").write_text(
                "# disposable controller fixture\n"
            )
            (root / "Makefile").write_text(
                "# fake Make receives the fixed -C/-f arguments\n"
            )
            for name in INPUTS:
                target = root / "scripts/resource-observer" / name
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(SOURCE / name, target)
            tools = root / "tools"
            tools.mkdir()
            make = tools / "make"
            make.write_text(
                "#!/usr/bin/env python3\n"
                "import json,os,sys,time\nfrom pathlib import Path\n"
                "Path('child-started').write_text(json.dumps({'args':sys.argv,'endpoint':os.environ.get('DOCKER_HOST'),'context':os.environ.get('DOCKER_CONTEXT')}))\n"
                f"if {tamper!r}:\n p=next(Path('results').glob('resources-*.jsonl')); data=p.read_bytes();p.rename(p.with_suffix('.original'));p.write_bytes(data)\n"
                "time.sleep(1.2)\nPath('child-finished').touch()\n"
                f"sys.exit({status})\n"
            )
            make.chmod(0o755)
            state = {"lists": 0, "inspects": 0}
            owner = {
                "Id": ID,
                "Image": "sha256:actual-image",
                "Config": {
                    "Image": "pinned:image",
                    "Labels": {
                        "com.docker.compose.project": PROJECT,
                        "com.docker.compose.project.working_dir": str(
                            root / "foreign" if foreign else root
                        ),
                    },
                },
                "HostConfig": {"Memory": 4294967296, "NanoCpus": 4000000000},
                "State": {"StartedAt": "2026-11-01T00:00:00Z"},
            }

            class Handler(BaseHTTPRequestHandler):
                protocol_version = "HTTP/1.1"

                def log_message(self, *args):
                    pass

                def do_GET(self):
                    path = urlsplit(self.path).path
                    code = 200
                    if path == "/version":
                        if stalled:
                            time.sleep(16)
                        code = version_status
                        payload = {"ApiVersion": "1.47"}
                    elif path == "/info":
                        payload = {"NCPU": 11, "MemTotal": 24 * 2**30}
                    elif path == "/containers/json":
                        assert json.loads(
                            parse_qs(urlsplit(self.path).query)["filters"][0]
                        ) == {"label": ["com.docker.compose.project=" + PROJECT]}
                        state["lists"] += 1
                        if listing_error and state["lists"] > 1:
                            code, payload = 503, {
                                "error": "deliberate collection failure"
                            }
                        else:
                            payload = [{"Id": ID, "Names": ["/owned-greptime-1"]}]
                    elif path == f"/containers/{ID}/json":
                        state["inspects"] += 1
                        payload = json.loads(json.dumps(owner))
                        if takeover and state["inspects"] >= 3:
                            payload["Config"]["Labels"][
                                "com.docker.compose.project.working_dir"
                            ] = str(root / "other-checkout")
                        if restart and state["inspects"] >= 3:
                            payload["State"]["StartedAt"] = "2026-11-01T00:00:01Z"
                    elif path == f"/containers/{ID}/stats":
                        payload = {
                            "read": "2026-11-02T00:00:00Z",
                            "cpu_stats": {
                                "cpu_usage": {"total_usage": 9007199254740993}
                            },
                            "memory_stats": {"usage": 42},
                        }
                    else:
                        raise AssertionError(self.path)
                    body = (
                        b" " * (16 * 1024 * 1024 + 1)
                        if oversized and path == "/info"
                        else json.dumps(payload).encode()
                    )
                    try:
                        self.send_response(code)
                        self.send_header("Content-Length", str(len(body)))
                        self.end_headers()
                        self.wfile.write(body)
                    except BrokenPipeError:
                        # Expected when the timeout/size control closes its client.
                        pass

            endpoint = root / "docker.sock"
            with Server(str(endpoint), Handler) as server:
                thread = threading.Thread(target=server.serve_forever, daemon=True)
                thread.start()
                environment = os.environ | {
                    "DOCKER_HOST": "unix://" + str(endpoint),
                    "PATH": str(tools) + os.pathsep + os.environ["PATH"],
                    "COMPOSE_PROJECT_NAME": PROJECT,
                    "HTTP_PROXY": "http://unreachable.invalid:1",
                }
                environment.pop("DOCKER_CONTEXT", None)
                try:
                    yield root, environment
                finally:
                    server.shutdown()
                    thread.join()

    def invoke(self, root, env):
        return subprocess.run(
            [BINARY, "driver-case", "PYTHON=python3"],
            cwd=root,
            env=env,
            capture_output=True,
            text=True,
            timeout=12,
        )

    def observations(self, root):
        (path,) = (root / "results").glob("resources-*.jsonl")
        return [json.loads(line) for line in path.read_text().splitlines()]

    def test_counter_projection_and_controller_failure_preserve_raw_evidence(self):
        with self.fixture(status=7) as (root, env):
            result = self.invoke(root, env)
            self.assertEqual(result.returncode, 7, result.stderr)
            self.assertTrue((root / "child-finished").exists())
            rows = self.observations(root)
            self.assertEqual(rows[0]["environment"]["docker_api"], "1.47")
            self.assertEqual(
                rows[1]["actors"][0]["counters"]["cpu_stats"]["cpu_usage"][
                    "total_usage"
                ],
                9007199254740993,
            )
            self.assertIn("configuration", rows[1]["actors"][0])
            self.assertNotIn("configuration", rows[2]["actors"][0])
            child = json.loads((root / "child-started").read_text())
            self.assertEqual(
                child["args"][1:5],
                ["--directory", str(root), "--file", str(root / "Makefile")],
            )
            self.assertEqual(rows[0]["command"], ["make", *child["args"][1:]])
            self.assertEqual(child["endpoint"], env["DOCKER_HOST"])
            self.assertIsNone(child["context"])
            (receipt,) = (root / "results").glob("resource-observation-*.json")
            self.assertIs(json.loads(receipt.read_text())["complete"], False)
            raw = next((root / "results").glob("resources-*.jsonl"))
            self.assertEqual(
                json.loads(receipt.read_text())["stream_sha256"],
                hashlib.sha256(raw.read_bytes()).hexdigest(),
            )
            reported = subprocess.run(
                [REPORTER, "resources", raw], capture_output=True, text=True, timeout=15
            )
            self.assertNotEqual(reported.returncode, 0)
            self.assertIn("Incomplete native resource observation", reported.stderr)

    def test_api_failure_drains_foreground_controller_and_fails(self):
        with self.fixture(listing_error=True) as (root, env):
            result = self.invoke(root, env)
            self.assertEqual(result.returncode, 1)
            self.assertTrue((root / "child-finished").exists())
            (receipt,) = (root / "results").glob("resource-observation-*.json")
            self.assertIn("503", json.loads(receipt.read_text())["collector_error"])

    def test_foreign_checkout_or_stale_source_refuses_before_controller(self):
        for foreign in (True, False):
            with self.subTest(foreign=foreign), self.fixture(foreign=foreign) as (
                root,
                env,
            ):
                if not foreign:
                    with (root / "scripts/resource-observer/src/docker.rs").open(
                        "a"
                    ) as stream:
                        stream.write("\n// stale source\n")
                result = self.invoke(root, env)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse((root / "child-started").exists())

    def test_restart_during_stats_is_a_gap_and_next_epoch_gets_configuration(self):
        with self.fixture(restart=True) as (root, env):
            result = self.invoke(root, env)
            self.assertEqual(result.returncode, 0, result.stderr)
            rows = self.observations(root)
            self.assertIn("collector_error", rows[1]["actors"][0])
            self.assertNotIn("counters", rows[1]["actors"][0])
            self.assertEqual(
                rows[2]["actors"][0]["configuration"]["started_at"],
                "2026-11-01T00:00:01Z",
            )

    def test_midrun_checkout_takeover_is_fatal_not_a_successful_gap(self):
        with self.fixture(takeover=True) as (root, env):
            result = self.invoke(root, env)
            self.assertNotEqual(result.returncode, 0)
            self.assertTrue((root / "child-finished").exists())
            (receipt,) = (root / "results").glob("resource-observation-*.json")
            proof = json.loads(receipt.read_text())
            self.assertFalse(proof["complete"])
            self.assertIn("Foreign container", proof["collector_error"])

    def test_replaced_capture_path_cannot_seal_a_different_inode(self):
        with self.fixture(tamper=True) as (root, env):
            result = self.invoke(root, env)
            self.assertNotEqual(result.returncode, 0)
            self.assertTrue((root / "child-finished").exists())
            (receipt,) = (root / "results").glob("resource-observation-*.json")
            proof = json.loads(receipt.read_text())
            self.assertFalse(proof["complete"])
            self.assertIsNone(proof["stream_sha256"])
            self.assertIn("Captured stream path changed", proof["collector_error"])
            self.assertTrue(list((root / "results").glob("resources-*.original")))

    def test_environment_http_status_size_and_deadline_are_enforced_before_child(self):
        for options in (
            dict(version_status=206),
            dict(oversized=True),
            dict(stalled=True),
        ):
            with self.subTest(options=options), self.fixture(**options) as (root, env):
                began = time.monotonic()
                result = subprocess.run(
                    [BINARY, "driver-case"],
                    cwd=root,
                    env=env,
                    capture_output=True,
                    text=True,
                    timeout=20,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse((root / "child-started").exists())
                self.assertLess(time.monotonic() - began, 19)

    def test_make_guard_prevents_redirected_builds_before_cargo(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            shutil.copyfile(ROOT / "Makefile", root / "Makefile")
            source = root / "scripts/resource-observer"
            source.mkdir(parents=True)
            sentinel = root / "cargo-invoked"
            cargo = root / "fake-cargo"
            cargo.write_text("#!/bin/sh\ntouch '" + str(sentinel) + "'\n")
            cargo.chmod(0o755)
            outsider = root / "outside"
            outsider.mkdir()
            (root / ".build").symlink_to(outsider, target_is_directory=True)
            result = subprocess.run(
                ["/usr/bin/make", "build-resource-observer", "CARGO=" + str(cargo)],
                cwd=root,
                text=True,
                capture_output=True,
                timeout=10,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(sentinel.exists())
            (root / ".build").unlink()
            dry = subprocess.run(
                [
                    "/usr/bin/make",
                    "-n",
                    "build-resource-observer",
                    "OBSERVER_MANIFEST=/foreign/Cargo.toml",
                    "OBSERVER_BUILD=/foreign/target",
                ],
                cwd=root,
                text=True,
                capture_output=True,
                timeout=10,
                check=True,
            )
            self.assertIn(
                '--manifest-path "scripts/resource-observer/Cargo.toml"', dry.stdout
            )
            self.assertIn('--target-dir ".build/resource-observer"', dry.stdout)
            self.assertNotIn("/foreign/", dry.stdout)

    def test_interrupt_drains_controller_and_never_publishes_complete(self):
        with self.fixture() as (root, env):
            child = subprocess.Popen(
                [BINARY, "driver-case"],
                cwd=root,
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            try:
                deadline = time.monotonic() + 5
                while (
                    not (root / "child-started").exists()
                    and time.monotonic() < deadline
                ):
                    time.sleep(0.02)
                self.assertTrue((root / "child-started").exists())
                child.send_signal(signal.SIGINT)
                stdout, stderr = child.communicate(timeout=8)
                self.assertEqual(child.returncode, 130, stdout + stderr)
                self.assertTrue((root / "child-finished").exists())
                (receipt,) = (root / "results").glob("resource-observation-*.json")
                self.assertIs(json.loads(receipt.read_text())["complete"], False)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait()


if __name__ == "__main__":
    unittest.main()
