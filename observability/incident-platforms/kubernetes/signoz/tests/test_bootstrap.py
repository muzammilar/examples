"""Native SigNoz bootstrap, with synthetic setup/API and fake command controls."""

import copy
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from evidence_check import preflight

ROOT = Path(__file__).resolve().parents[1]


def envelope(stdout="", exit=0, stderr=""):
    return {"exit": exit, "stdout": stdout, "stderr": stderr}


def setup(replicas=1):
    return {
        "migration": envelope(
            "job.batch/signoz-telemetrystore-migrator condition met\n"
        ),
        "statefulset": {"spec": {"replicas": replicas}},
        "helm": envelope("synthetic Helm success\n"),
        "rollouts": [envelope(), envelope()],
        "probe_rounds": [
            [
                {"signal": signal, **envelope("{}")}
                for signal in ["metrics", "logs", "traces"]
            ]
        ],
    }


class NativeBootstrap(unittest.TestCase):
    def setUp(self):
        self.binary = preflight(ROOT)[0]

    def replay(self, request):
        result = subprocess.run(
            [self.binary, "--signoz-bootstrap-replay"],
            input=json.dumps(request),
            text=True,
            capture_output=True,
            check=True,
            env={},
            timeout=10,
        )
        return json.loads(result.stdout)

    def test_only_zero_replicas_start_app_after_telemetry_migration(self):
        for replicas in [0, 1, 2]:
            result = self.replay(setup(replicas))
            self.assertTrue(result["outcome"]["passed"])
            tools = [c["tool"] for c in result["calls"]]
            self.assertEqual(tools.count("helm"), int(replicas == 0))
            self.assertEqual(result["calls"][0]["args"][0], "wait")
            self.assertEqual(
                result["calls"][1]["args"],
                ["get", "statefulset/signoz", "--output=json"],
            )
            self.assertEqual("app-start.log" in result["files"], replicas == 0)
            self.assertEqual(
                len(json.loads(result["files"]["empty-otlp-probes.json"])), 1
            )

    def test_migration_or_startup_failure_never_reaches_ingress(self):
        request = setup(0)
        request["migration"] = envelope("migration failed", 1)
        result = self.replay(request)
        self.assertFalse(result["outcome"]["passed"])
        self.assertEqual(len(result["calls"]), 1)
        self.assertEqual(
            result["files"], {"telemetry-migration.log": "migration failed"}
        )
        request = setup(0)
        request["helm"] = envelope("startup failed", 1)
        result = self.replay(request)
        self.assertFalse(result["outcome"]["passed"])
        self.assertEqual(len(result["calls"]), 3)
        self.assertIn("app-start.log", result["files"])

    def test_missing_or_malformed_setup_cannot_start_app(self):
        for state in [
            None,
            {},
            {"spec": {}},
            {"spec": {"replicas": True}},
            {"spec": {"replicas": 0.0}},
            {"spec": {"replicas": -1}},
        ]:
            with self.subTest(state=state):
                request = setup()
                request["statefulset"] = state
                result = self.replay(request)
                self.assertFalse(result["outcome"]["passed"])
                self.assertFalse(any(c["tool"] == "helm" for c in result["calls"]))

    def test_all_three_empty_service_probes_must_succeed_in_one_round(self):
        for changed in ["missing", "foreign", "float"]:
            request = setup()
            if changed == "missing":
                request["probe_rounds"][0].pop()
            elif changed == "foreign":
                request["probe_rounds"][0][1]["signal"] = "metrics"
            else:
                request["probe_rounds"][0][1]["exit"] = 0.0
            self.assertFalse(self.replay(request)["outcome"]["passed"])
        request = setup()
        failed = copy.deepcopy(request["probe_rounds"][0])
        failed[0]["exit"] = 1
        request["probe_rounds"].insert(0, failed)
        result = self.replay(request)
        self.assertTrue(result["outcome"]["passed"])
        self.assertEqual(len(json.loads(result["files"]["empty-otlp-probes.json"])), 2)

    def test_active_private_context_and_cache_fence_helm_inputs_and_cleanup(self):
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory).resolve()
            root = base / "signoz"
            for path in [
                root / "deploy",
                root / "results",
                root / "scripts",
                root / ".build/charts",
                base / "deployment-tools",
            ]:
                path.mkdir(parents=True, exist_ok=True)
            config = json.loads((ROOT / "deploy/lab.json").read_text())
            chart = b"synthetic pinned chart bytes"
            config["releases"][0]["sha256"] = hashlib.sha256(chart).hexdigest()
            (root / "deploy/lab.json").write_text(json.dumps(config))
            (root / "deploy/values.yaml").write_text("synthetic: lab-only\n")
            (root / "results/kubeconfig").write_text(
                "owned certificate-only fake config"
            )
            (root / "scripts/bootstrap.py").write_bytes(
                (ROOT / "scripts/bootstrap.py").read_bytes()
            )
            (base / "deployment-tools/evidence_check.py").write_bytes(
                (ROOT / "scripts/evidence_check.py").read_bytes()
            )
            kube = root / "kubectl"
            helm = root / "helm"
            kube.write_text(
                f"""#!{sys.executable}
import json,sys,os
from pathlib import Path
root=Path(__file__).parent
argv=sys.argv[1:]
private=Path(argv[1]);attempt=private.parent
assert argv[:8]==["--kubeconfig",str(private),"--context","kind-signoz-incident","--namespace","incident-lab","--cache-dir",str(attempt/"cache")]
assert private.parent.parent==root/"results/bootstrap-attempts" and private.read_text()=="owned certificate-only fake config"
assert not os.environ.get("HOME") and not os.environ.get("AWS_PROFILE")
args=argv[8:]
if args[0]=="get" and (root/"mutate-config").exists():(root/"results/kubeconfig").write_text("changed during observation")
with (root/"commands.jsonl").open("a") as f:f.write(json.dumps(args)+"\\n")
if args[0]=="wait":print("job.batch/signoz-telemetrystore-migrator condition met")
elif args[0]=="get":print(json.dumps({{"spec":{{"replicas":json.loads((root/"replicas.json").read_text())}}}}))
elif args[0]=="rollout":print("rollout ready")
else:
 assert args[-1] in ["http://signoz-collector:4318/v1/"+s for s in ["metrics","logs","traces"]]
 assert args[5:]==["wget","-T","5","-q","-O","-","--header=Content-Type: application/json","--post-data={{}}",args[-1]]
 print("{{}}")
"""
            )
            kube.chmod(0o700)
            helm.write_text(
                f"""#!{sys.executable}
import os,sys
from pathlib import Path
root=Path(__file__).parent
argv=sys.argv[1:];private=Path(argv[1]);attempt=private.parent
assert argv[:6]==["--kubeconfig",str(private),"--kube-context","kind-signoz-incident","--namespace","incident-lab"]
assert all(Path(os.environ[k]).parent==attempt for k in ["HELM_CACHE_HOME","HELM_CONFIG_HOME","HELM_DATA_HOME","HELM_REGISTRY_CONFIG","HELM_REPOSITORY_CONFIG","HELM_REPOSITORY_CACHE","HELM_PLUGINS"])
args=argv[6:]
assert args==["upgrade","signoz",str(attempt/"signoz.tgz"),"--values",str(attempt/"values.yaml"),"--wait","--timeout","5m"]
assert Path(args[2]).read_bytes()==b"synthetic pinned chart bytes"
(root/"helm-called").write_text("owned mutation")
print("synthetic Helm success")
"""
            )
            helm.chmod(0o700)

            def launch(attempt):
                result = subprocess.run(
                    [self.binary, "--signoz-bootstrap"],
                    cwd=root,
                    input=json.dumps(
                        {
                            "attempt": attempt * 32,
                            "kubectl": str(kube),
                            "helm": str(helm),
                            "kubeconfig_sha256": hashlib.sha256(
                                (root / "results/kubeconfig").read_bytes()
                            ).hexdigest(),
                        }
                    ),
                    text=True,
                    capture_output=True,
                    env={},
                    timeout=15,
                )
                return result, root / "results/bootstrap-attempts" / (attempt * 32)

            # Retained app does not need a chart or Helm mutation.
            (root / "replicas.json").write_text("1")
            result, attempt = launch("a")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse((root / "helm-called").exists())
            self.assertFalse((attempt / "kubeconfig").exists())
            self.assertTrue((attempt / "status.json").is_file())
            # An unstarted app stays fenced on missing or changed cache.
            (root / "replicas.json").write_text("0")
            for name, body in [("b", None), ("c", b"wrong cache")]:
                if body is not None:
                    (root / ".build/charts/signoz.tgz").write_bytes(body)
                result, attempt = launch(name)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse((root / "helm-called").exists())
                self.assertFalse((attempt / "status.json").exists())
                self.assertTrue((attempt / "failure.json").is_file())
                self.assertFalse((attempt / "kubeconfig").exists())
            (root / ".build/charts/signoz.tgz").write_bytes(chart)
            result, attempt = launch("d")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertTrue((root / "helm-called").is_file())
            self.assertFalse((attempt / "kubeconfig").exists())
            self.assertTrue((attempt / "status.json").is_file())

            (root / "helm-called").unlink()
            (root / "mutate-config").touch()
            result, attempt = launch("e")
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse((root / "helm-called").exists())
            self.assertFalse((attempt / "status.json").exists())
            self.assertFalse((attempt / "kubeconfig").exists())
            self.assertIn(
                "kubeconfig changed",
                json.loads((attempt / "failure.json").read_text())["error"],
            )
