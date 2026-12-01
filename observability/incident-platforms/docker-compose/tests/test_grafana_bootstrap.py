"""Native Grafana setup with a disposable fake Docker CLI, never a daemon."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import platform_bootstrap as native

ROLES = [
    ("prometheus", 2_000_000_000, 3 * 2**30),
    ("loki", 2_000_000_000, 4 * 2**30),
    ("tempo", 2_000_000_000, 3 * 2**30),
    ("grafana", 1_500_000_000, 1536 * 2**20),
    ("grafana-collector", 500_000_000, 512 * 2**20),
]


def native_tests_enabled():
    required = os.environ.get("GRAFANA_BOOTSTRAP_TEST_REQUIRED") == "1"
    return required or (
        os.environ.get("PLATFORM", "grafana") == "grafana" and native.BINARY.is_file()
    )


@unittest.skipUnless(
    native_tests_enabled(), "Run make check-grafana-bootstrap for native controls"
)
class NativeStartup(unittest.TestCase):
    def setUp(self):
        native.preflight()
        self.temporary = self.enterContext(tempfile.TemporaryDirectory())
        self.root = Path(self.temporary).resolve() / "docker-compose"
        self.root.mkdir()
        (self.root / "compose.yaml").write_text("services: {}\n")
        self.config = {
            "services": {
                role: {"image": "public.invalid/" + role + "@sha256:" + "a" * 64}
                for role, _, _ in ROLES
            }
        }
        self.config["volumes"] = {
            name: {"name": "obs-incident-platforms_" + name}
            for name in (
                "grafana-prometheus",
                "grafana-loki",
                "grafana-tempo",
                "grafana-app",
                "grafana-queue",
            )
        }
        self.rows = {
            role: {
                "Id": format(index, "064x"),
                "Image": "sha256:" + "a" * 64,
                "Config": {
                    "Image": self.config["services"][role]["image"],
                    "Labels": {
                        "com.docker.compose.project": "obs-incident-platforms",
                        "com.docker.compose.service": role,
                        "com.docker.compose.project.working_dir": str(self.root),
                    },
                },
                "State": {"Running": True, "Paused": False, "Pid": 123},
                "HostConfig": {"NanoCpus": cpu, "Memory": memory},
                "Mounts": [],
            }
            for index, (role, cpu, memory) in enumerate(ROLES, 1)
        }
        self.state = {
            "config": self.config,
            "rows": self.rows,
            "sources": {"main.go": "b" * 64},
            "flags": {},
        }
        self.docker = self.root / "fake-docker"
        self.docker.write_text(
            f"""#!{sys.executable}
import json,os,sys
from pathlib import Path
root=Path(__file__).parent
state=json.loads((root/"state.json").read_text());flags=state["flags"]
argv=sys.argv[1:]
assert argv[:1]==["--config"] and argv[2:4]==["--host","unix:///synthetic-owned.sock"]
anonymous=json.loads((Path(argv[1])/"config.json").read_text())
assert set(anonymous)=={{"cliPluginsExtraDirs"}}
assert all(p.startswith(("/Applications/Docker.app/","/usr/")) for p in anonymous["cliPluginsExtraDirs"])
assert not os.environ.get("HOME") and not os.environ.get("AWS_PROFILE") and not os.environ.get("DOCKER_CONFIG")
args=argv[4:]
with (root/"commands.jsonl").open("a") as f:f.write(json.dumps(args)+"\\n")
if args[0]=="ps":
 if "--format" in args:sys.stdout.write("obs-incident-platforms-foreign|\\n" if flags.get("competitor") else "")
 else:print("\\n".join(v["Id"] for v in state["rows"].values()))
elif args[0]=="inspect":
 row=next(r for r in state["rows"].values() if r["Id"]==args[1])
 if flags.get("foreign"):row["Config"]["Labels"]["com.docker.compose.project.working_dir"]="/foreign"
 print(json.dumps([row]))
elif args[0]=="volume":
 if args[1]=="ls":sys.stdout.write("obs-incident-platforms_grafana-app" if flags.get("volume") else "")
 else:print(json.dumps([{{"Name":"obs-incident-platforms_grafana-app","Labels":{{"lab.incident-platforms.grafana-checkout":flags.get("volume_label","")}}}}]))
elif args[:2]==["image","inspect"]:
 if flags.get("flood"):sys.stdout.write("x"*(8*1024*1024));sys.stdout.flush()
 sys.exit(1 if flags.get("pull") else 0)
elif args[0]=="pull":
 print("anonymous pinned pull")
 sys.exit(1 if flags.get("pull_failure") else 0)
else:
 assert args[:3]==["compose","--project-name","obs-incident-platforms"]
 assert args[3:9]==["--project-directory",str(root),"--env-file","/dev/null","--file",str(root/"compose.yaml")]
 args=args[9:]
 if args[:2]==["--profile","grafana"]:print(json.dumps(state["config"]))
 elif args[0]=="ps":
  if args[1:]==["--quiet","incident-workload","incident-publisher","incident-reader"]:print("live" if flags.get("actors") else "")
  elif args[1:3]==["--all","--quiet"]:print(state["rows"][args[-1]]["Id"])
  else:print("")
 elif args[0]=="up":(root/"up-called").touch()
 elif args[0]=="run":
  (root/"run-called").touch()
  if "incident-workload" in args:
   if args[-1]=="--mode=manifest":
    for name,digest in state["sources"].items():print(digest+"  "+name)
   elif args[-1]=="--mode=filesystem":print(json.dumps({{"filesystem_available_bytes":flags.get("free",10*2**30)}}))
   else:assert args[-2:]==["--mode=health","--backend=grafana"];print("all native roles ready")
  else:
   role=args[-1]
   assert role in ["grafana-prometheus-init","grafana-loki-init","grafana-tempo-init","grafana-app-init"]
   print("initialized "+role)
   if flags.get("fail_init")==role:sys.exit(1)
 else:raise AssertionError(args)
"""
        )
        self.docker.chmod(0o700)

    def invoke(self, mode="bootstrap"):
        (self.root / "state.json").write_text(json.dumps(self.state))
        result = subprocess.run(
            [native.BINARY, mode],
            cwd=self.root,
            env={},
            text=True,
            input=json.dumps(
                {
                    "docker": str(self.docker),
                    "endpoint": "unix:///synthetic-owned.sock",
                    "project": "obs-incident-platforms",
                    "uid": 501,
                    "attempt": "a" * 32,
                    "sources": {"main.go": "b" * 64},
                }
            ),
            capture_output=True,
            timeout=15,
        )
        attempt = (
            self.root
            / (
                "results/platforms/grafana/bootstrap"
                if mode == "bootstrap"
                else ".build/grafana-active"
            )
            / ("a" * 32)
        )
        return result, attempt

    def test_complete_native_bootstrap_is_not_source_qualification(self):
        result, attempt = self.invoke()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            json.loads((attempt / "status.json").read_text()),
            {"native_roles_ready": True, "source_qualified": False},
        )
        self.assertEqual(
            set(json.loads((attempt / "effective-roles.json").read_text())),
            {r for r, _, _ in ROLES},
        )
        self.assertTrue((self.root / "up-called").is_file())
        for role in ["prometheus", "loki", "tempo", "app"]:
            self.assertTrue((attempt / ("grafana-" + role + "-init.log")).is_file())

    def test_foreign_checkout_competitor_and_live_actors_block_before_run(self):
        for key in ["foreign", "competitor", "actors"]:
            with self.subTest(key=key):
                self.state["flags"] = {key: True}
                # Each invocation owns a separate attempt, never reuses history.
                self.root.joinpath("results").mkdir(exist_ok=True)
                result, attempt = self.invoke()
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse((self.root / "run-called").exists())
                self.assertFalse((attempt / "status.json").exists())
                self.assertTrue((attempt / "failure.json").exists())
                # Reset only this test's fresh fixture for the next independent case.
                import shutil

                shutil.rmtree(self.root / "results")

    def test_initializer_failure_keeps_partial_output_without_starting_stack(self):
        self.state["flags"] = {"fail_init": "grafana-tempo-init"}
        result, attempt = self.invoke()
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue((attempt / "grafana-loki-init.log").exists())
        self.assertFalse((attempt / "grafana-tempo-init.log").exists())
        self.assertTrue((attempt / "failure.json").exists())
        self.assertFalse((attempt / "status.json").exists())
        self.assertFalse((self.root / "up-called").exists())

    def test_image_pull_and_disk_failure_remain_failed(self):
        self.state["flags"] = {"pull": True, "pull_failure": True}
        result, attempt = self.invoke()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(
            "anonymous pinned pull", (attempt / "prometheus-pull.log").read_text()
        )
        self.assertFalse((self.root / "up-called").exists())
        self.assertFalse((attempt / "grafana-prometheus-init.log").exists())

    def test_low_capacity_prevents_initializer_and_up(self):
        self.state["flags"] = {"free": 8 * 2**30 - 1}
        result, attempt = self.invoke()
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue((attempt / "filesystem.json").exists())
        self.assertFalse((attempt / "grafana-prometheus-init.log").exists())
        self.assertFalse((self.root / "up-called").exists())

    def test_output_retention_is_bounded(self):
        self.state["flags"] = {"flood": True}
        result, attempt = self.invoke()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Oversized native command output", result.stderr)
        outputs = list(attempt.glob("command-*.stdout"))
        self.assertTrue(any(p.stat().st_size == 4 * 1024 * 1024 for p in outputs))
        self.assertTrue(all(p.stat().st_size <= 4 * 1024 * 1024 for p in outputs))
        self.assertFalse((attempt / "status.json").exists())
        self.assertTrue((attempt / "failure.json").exists())

    def test_unproven_detached_volume_refused_before_tool(self):
        self.state["flags"] = {"volume": True}
        result, attempt = self.invoke()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Unproven Grafana volume", result.stderr)
        self.assertFalse((self.root / "run-called").exists())

    def test_checkout_label_admits_owned_detached_volume(self):
        self.state["flags"] = {"volume": True, "volume_label": str(self.root)}
        result, _ = self.invoke()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_legacy_volume_requires_exact_owned_role_attachment(self):
        self.state["flags"] = {"volume": True}
        self.rows["grafana"]["Mounts"] = [
            {
                "Type": "volume",
                "Name": "obs-incident-platforms_grafana-app",
                "Destination": "/var/lib/grafana",
            }
        ]
        result, _ = self.invoke()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_legacy_wrong_destination_does_not_admit_volume(self):
        self.state["flags"] = {"volume": True}
        self.rows["grafana"]["Mounts"] = [
            {
                "Type": "volume",
                "Name": "obs-incident-platforms_grafana-app",
                "Destination": "/foreign",
            }
        ]
        result, _ = self.invoke()
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.root / "run-called").exists())

    def test_active_budget_image_and_running_types_are_checked(self):
        self.rows["grafana"]["HostConfig"]["Memory"] = float(1536 * 2**20)
        result, _ = self.invoke("active")
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.root / "run-called").exists())


class SourceGate(unittest.TestCase):
    def test_stale_tool_refuses_before_controller_import(self):
        with patch.object(
            native, "identity", return_value=("current", "binary")
        ), patch.object(
            native.subprocess, "check_output", return_value="stale"
        ), patch.object(
            native.subprocess, "run"
        ) as run:
            with self.assertRaisesRegex(RuntimeError, "stale"):
                native.run("bootstrap")
            run.assert_not_called()

    def test_current_declared_workload_links_and_foreign_link_refusal(self):
        self.assertIn("main.go", native.sources())
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory).resolve()
            root = base / "docker-compose"
            root.mkdir()
            source = base / "incident-workload"
            source.mkdir()
            root.joinpath("incident-workload").symlink_to("../incident-workload")
            source.joinpath("corpus.go").symlink_to("../../foreign/source.go")
            for name in ["go.mod", "go.sum"]:
                (source / name).write_text("fixture")
            with patch.object(native, "ROOT", root), self.assertRaisesRegex(
                RuntimeError, "tracked workload link"
            ):
                native.sources()


@unittest.skipUnless(
    native_tests_enabled(), "Run make check-grafana-bootstrap for native replay"
)
class ArchivedExitControls(unittest.TestCase):
    def test_checked_nonzero_exits_cannot_replay_as_success(self):
        path = native.ROOT / ".build/grafana-bootstrap-legacy.dknnb3qm/expected.json"
        if not path.is_file():
            self.skipTest("Ignored authentic startup envelope unavailable")
        import copy

        original = next(
            row for row in json.loads(path.read_text()) if row["outcome"]["passed"]
        )
        for kind in ("initializer", "filesystem", "pull"):
            row = copy.deepcopy(original)
            if kind == "initializer":
                event = next(
                    v
                    for v in row["events"]
                    if v["operation"] == "compose" and v["args"][0] == "run"
                )
            elif kind == "filesystem":
                event = next(
                    v
                    for v in row["events"]
                    if v["operation"] == "tool" and v["args"] == ["--mode=filesystem"]
                )
            else:
                event = next(
                    (v for v in row["events"] if v["operation"] == "pull"), None
                )
                if event is None:
                    inspect = next(
                        v for v in row["events"] if v["operation"] == "image-inspect"
                    )
                    inspect["exit"] = 1
                    event = {
                        "operation": "pull",
                        "image": inspect["image"],
                        "stdout": "failed",
                        "stderr": "",
                        "exit": 0,
                    }
                    row["events"].insert(row["events"].index(inspect) + 1, event)
            event["exit"] = 1
            result = subprocess.run(
                [native.BINARY, "replay"],
                input=json.dumps(
                    {
                        "events": row["events"],
                        "manifest": row["produced"]["source.json"],
                    }
                ),
                text=True,
                capture_output=True,
                check=True,
                env={},
            )
            observed = json.loads(result.stdout)
            self.assertFalse(observed["outcome"]["passed"], kind)
            self.assertNotIn("status.json", observed["produced"], kind)
