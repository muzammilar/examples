"""Exercise the real observer executable against a Unix-only Docker fixture."""

from http.server import BaseHTTPRequestHandler
import json
import os
from pathlib import Path
import shutil
from socketserver import UnixStreamServer
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from urllib.parse import parse_qs, urlsplit


ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / ".build/resource-observer/debug/juicefs-resource-observer"
PROJECT = "juicefs-dependency-recovery"
PROJECT_LABEL = "com.docker.compose.project"
ID = "a" * 64
EPOCH = "2026-11-26T10:24:52.762314136Z"


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        route = urlsplit(self.path)
        fixture = self.server
        fixture.requests.append(route.path)
        status = 200
        if route.path == "/version":
            result = {"ApiVersion": "1.56"}
        elif route.path == "/info":
            result = {"NCPU": 8, "Architecture": "aarch64", "Driver": "test"}
        elif route.path == "/containers/json":
            fixture.filters = json.loads(parse_qs(route.query)["filters"][0])
            result = [{"Id": ID, "Names": ["/owned"], "Labels": {PROJECT_LABEL: fixture.project}}]
        elif route.path == f"/containers/{ID}/json":
            epoch = EPOCH if not (fixture.restart and fixture.stats_read) else "2026-11-26T10:25:52Z"
            result = {
                "Id": ID,
                "Image": "sha256:fixture",
                "Config": {"Image": "fixture", "Labels": {PROJECT_LABEL: PROJECT}},
                "HostConfig": {"Memory": 536870912, "NanoCpus": 1000000000},
                "State": {"StartedAt": epoch},
            }
        elif route.path == f"/containers/{ID}/stats":
            fixture.stats_read = True
            fixture.stats_query = parse_qs(route.query)
            fixture.stats_requested.set()
            fixture.release_stats.wait(timeout=3)
            result = {
                "read": fixture.read_at,
                "cpu_stats": {"cpu_usage": {"total_usage": 9007199254740993}},
                "memory_stats": {"usage": 2097152},
                "blkio_stats": {"io_service_bytes_recursive": [{"op": "Write", "value": 8192}]},
            }
        else:
            result = {"error": "unregistered request"}
            status = 404
        body = json.dumps(result).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        return


@unittest.skipUnless(BINARY.is_file(), "build the JuiceFS resource observer first")
class Observer(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(dir="/tmp", prefix="juicefs-observer-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.endpoint = "unix://" + str(self.root / "docker.sock")
        self.daemon = UnixStreamServer(str(self.root / "docker.sock"), Handler)
        self.daemon.project = PROJECT
        self.daemon.restart = False
        self.daemon.stats_read = False
        self.daemon.read_at = EPOCH
        self.daemon.stats_requested = threading.Event()
        self.daemon.release_stats = threading.Event()
        self.daemon.release_stats.set()
        self.daemon.requests = []
        self.addCleanup(self.daemon.server_close)
        threading.Thread(target=self.daemon.serve_forever, daemon=True).start()
        self.addCleanup(self.daemon.shutdown)
        (self.root / "scripts").mkdir()
        (self.root / "scripts/control.py").write_text(
            "import json, os, sys, time\n"
            "from pathlib import Path\n"
            "phase = Path(os.environ['JUICEFS_PHASE_DIR'])\n"
            "(phase / 'fixture-child.json').write_text(json.dumps({\n"
            "    'endpoint': os.environ['DOCKER_HOST'], 'pid': os.getpid(),\n"
            "    'context': os.environ.get('DOCKER_CONTEXT')}))\n"
            "try:\n"
            "    time.sleep(1.5 if sys.argv[1] == 'backup' else 0.25)\n"
            "finally:\n"
            "    (phase / 'cleanup-completed').touch()\n"
            "sys.exit(7 if sys.argv[1] == 'verify' else 0)\n"
        )

    def start(self, action="test", endpoint=None):
        return subprocess.Popen(
            [BINARY, sys.executable, action], cwd=self.root,
            env={"PATH": os.defpath, "DOCKER_HOST": endpoint or self.endpoint},
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )

    def run_observer(self, action="test", endpoint=None):
        with self.start(action, endpoint) as process:
            try:
                stdout, stderr = process.communicate(timeout=10)
            except subprocess.TimeoutExpired:
                process.terminate()
                raise
            return process.returncode, stdout, stderr

    def read_capture(self):
        (evidence,) = (self.root / "results").glob("*/resources-*.jsonl")
        return evidence.parent, [json.loads(line) for line in evidence.read_text().splitlines()]

    def test_tracks_only_owned_id_and_matches_child_endpoint(self):
        code, _, error = self.run_observer()
        self.assertEqual(code, 0, error)
        phase, (header, first, *_) = self.read_capture()
        child = json.loads((phase / "fixture-child.json").read_bytes())
        self.assertEqual(child["endpoint"], self.endpoint)
        self.assertIsNone(child["context"])
        self.assertEqual(header["environment"]["docker_api"], "1.56")
        self.assertEqual(self.daemon.filters, {"label": [f"{PROJECT_LABEL}={PROJECT}"]})
        self.assertEqual(self.daemon.stats_query, {"stream": ["false"], "one-shot": ["true"]})
        (actor,) = first["actors"]
        self.assertEqual(actor["configuration"]["started_at"], EPOCH)
        self.assertEqual(actor["counters"]["cpu_stats"]["cpu_usage"]["total_usage"], 9007199254740993)
        self.assertNotIn("networks", actor["counters"])

    def test_restarted_actor_yields_unavailable_counters(self):
        self.daemon.restart = True
        code, _, error = self.run_observer()
        self.assertEqual(code, 0, error)
        _, (_, first, *_) = self.read_capture()
        (actor,) = first["actors"]
        self.assertIn("restarted during counter observation", actor["collector_error"])
        self.assertNotIn("counters", actor)

    def test_stale_stats_timestamp_yields_unavailable_counters(self):
        self.daemon.read_at = "2026-11-26T10:24:51Z"
        code, _, error = self.run_observer()
        self.assertEqual(code, 0, error)
        _, (_, first, *_) = self.read_capture()
        (actor,) = first["actors"]
        self.assertIn("predates the observed container epoch", actor["collector_error"])
        self.assertNotIn("counters", actor)

    def test_foreign_container_is_refused_before_stat_request(self):
        self.daemon.project = "another-project"
        code, _, error = self.run_observer()
        self.assertEqual(code, 1)
        self.assertIn("unowned container", error)
        self.assertNotIn(f"/containers/{ID}/json", self.daemon.requests)
        self.assertFalse(self.daemon.stats_read)
        phase, _ = self.read_capture()
        receipt = json.loads((phase / "resource-observation.json").read_bytes())
        self.assertFalse(receipt["complete"])
        self.assertEqual(receipt["controller_exit_code"], 0)
        self.assertTrue((phase / "cleanup-completed").is_file())

    def test_nonlocal_endpoint_fails_without_starting_controller(self):
        code, _, error = self.run_observer(endpoint="tcp://127.0.0.1:2375")
        self.assertEqual(code, 1)
        self.assertIn("local Unix Docker socket", error)
        self.assertFalse(self.daemon.requests)
        self.assertFalse(list(self.root.glob("results/*")))

    def test_child_failure_keeps_raw_evidence_and_status(self):
        code, _, error = self.run_observer("verify")
        self.assertEqual(code, 7, error)
        _, events = self.read_capture()
        self.assertGreaterEqual(len(events), 2)

    def test_normal_make_target_invokes_this_observer(self):
        local = self.root / BINARY.relative_to(ROOT)
        local.parent.mkdir(parents=True)
        shutil.copy2(BINARY, local)
        result = subprocess.run(
            ["make", "-f", str(ROOT / "Makefile"), "test", "CARGO=true", f"PYTHON={sys.executable}"],
            cwd=self.root,
            env={"PATH": os.defpath, "DOCKER_HOST": self.endpoint},
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        phase, (header, sample, *_) = self.read_capture()
        self.assertEqual(header["command"][2], "test")
        self.assertTrue((phase / "fixture-child.json").is_file())
        self.assertEqual(sample["actors"][0]["id"], ID)

    def test_repeat_in_same_epoch_retains_last_good_baseline(self):
        code, _, error = self.run_observer("backup")
        self.assertEqual(code, 0, error)
        _, (_, first, second, *_) = self.read_capture()
        self.assertIn("counters", first["actors"][0])
        self.assertIn("repeats or regresses", second["actors"][0]["collector_error"])
        self.assertNotIn("counters", second["actors"][0])

    def test_observer_termination_drains_controller_and_discards_partial_sample(self):
        self.daemon.release_stats.clear()
        with self.start("backup") as process:
            try:
                deadline = time.monotonic() + 5
                while time.monotonic() < deadline:
                    marker = next(self.root.glob("results/*/fixture-child.json"), None)
                    if marker and marker.stat().st_size:
                        child = json.loads(marker.read_bytes())
                        break
                    time.sleep(0.01)
                else:
                    self.fail("controller did not publish its process identity")
            finally:
                self.assertTrue(self.daemon.stats_requested.wait(timeout=3))
                process.terminate()
                self.daemon.release_stats.set()
                process.communicate(timeout=10)
        self.assertEqual(process.returncode, 143)
        phase, events = self.read_capture()
        self.assertTrue((phase / "cleanup-completed").is_file())
        self.assertEqual(len(events), 1)
        with self.assertRaises(ProcessLookupError):
            os.kill(child["pid"], 0)
