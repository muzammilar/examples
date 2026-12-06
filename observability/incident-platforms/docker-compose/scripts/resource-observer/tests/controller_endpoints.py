"""Run the actual local controller's status path against a recording Docker CLI."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

# Keep the example-local test link; resolving it would select the shared source.
ROOT = Path(__file__).absolute().parents[1]


class ObserverEndpointTests(unittest.TestCase):
    def run_controller(self, endpoint):
        with tempfile.TemporaryDirectory(prefix="observer-endpoint-") as temporary:
            fixture = Path(temporary).resolve()
            (fixture / "scripts").mkdir()
            (fixture / "results").mkdir()
            (fixture / "results/backend-id").write_text("owned-cid\n")
            (fixture / "results/ownership.json").write_text("{}\n")
            source = next(ROOT / "scripts" / name for name in ("control.py", "lab.py", "lab.sh") if (ROOT / "scripts" / name).is_file())
            script = fixture / "scripts" / source.name
            shutil.copyfile(source, script)
            if (ROOT / "scripts/ingress_mode.py").exists():
                shutil.copyfile(ROOT / "scripts/ingress_mode.py", fixture / "scripts/ingress_mode.py")
            tools = fixture / "tools"
            tools.mkdir()
            docker = tools / "docker"
            docker.write_text("#!" + sys.executable + "\n" + '''import json, os, sys
from pathlib import Path
args = sys.argv[1:]
with open(os.environ["ENDPOINT_CALLS"], "a") as stream:
    stream.write(json.dumps({"args": args, "host": os.environ.get("DOCKER_HOST"), "context": os.environ.get("DOCKER_CONTEXT")}) + "\\n")
if args[:2] == ["context", "inspect"]:
    print("unix:///different-context.sock")
elif "ps" in args and "--quiet" in args:
    print("owned-cid")
elif "inspect" in args:
    print(os.environ["ENDPOINT_FIXTURE_ROOT"])
''')
            docker.chmod(0o700)
            log = fixture / "calls.jsonl"
            environment = dict(os.environ, PATH=str(tools) + ":/usr/bin:/bin", ENDPOINT_CALLS=str(log), ENDPOINT_FIXTURE_ROOT=str(fixture), DOCKER_CONTEXT="different-context", PLATFORM="openobserve", OPENOBSERVE_SERVICE="openobserve-sync", INGRESS_MODE="native", PYTHONDONTWRITEBYTECODE="1")
            environment.pop("DOCKER_HOST", None)
            if endpoint is not None:
                environment["DOCKER_HOST"] = endpoint
            program = ["/bin/bash", str(script)] if source.suffix == ".sh" else [sys.executable, str(script)]
            result = subprocess.run([*program, "status"], cwd=fixture, env=environment, text=True, capture_output=True, timeout=10)
            calls = [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []
            return result, calls

    def test_actual_controller_routes_to_the_observer_endpoint(self):
        for endpoint in ("unix:///pinned-observer.sock", None):
            with self.subTest(endpoint=endpoint):
                result, calls = self.run_controller(endpoint)
                self.assertEqual(result.returncode, 0, result.stderr)
                selected = endpoint or "unix:///different-context.sock"
                discovery = [row for row in calls if row["args"][:2] == ["context", "inspect"]]
                self.assertEqual(len(discovery), int(endpoint is None))
                commands = [row for row in calls if row not in discovery]
                self.assertTrue(commands)
                for row in commands:
                    args = row["args"]
                    routed = args[args.index("--host") + 1] if "--host" in args else row["host"]
                    self.assertEqual(routed, selected)
                    self.assertIsNone(row["context"])

    def test_remote_and_relative_endpoints_fail_before_any_docker_command(self):
        for endpoint in ("tcp://remote:2375", "unix://relative.sock", ""):
            with self.subTest(endpoint=endpoint):
                result, calls = self.run_controller(endpoint)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(calls, [])


if __name__ == "__main__":
    unittest.main()
