"""Pure native response admission and fake kubectl; no Docker/Kubernetes access."""

import copy
import hashlib
import json
from pathlib import Path
import subprocess
import re
import shutil
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from evidence_check import preflight

ROOT = Path(__file__).resolve().parents[1]
RESPONSE = {"status": 200, "body": "{}", "cookies": []}


def responses():
    return {
        "ready": copy.deepcopy(RESPONSE),
        "installation-before": RESPONSE | {"body": '{"isTeamExisting":false}'},
        "native-auth": RESPONSE | {"cookies": ["sid=local-test; HttpOnly"]},
        "team": copy.deepcopy(RESPONSE),
        "connections": copy.deepcopy(RESPONSE),
        "sources": copy.deepcopy(RESPONSE),
        "collector-health": copy.deepcopy(RESPONSE),
        "ingress-auth": {
            "unauthorized": RESPONSE | {"status": 401},
            "authorized": copy.deepcopy(RESPONSE),
        },
    }


class NativeBootstrap(unittest.TestCase):
    def setUp(self):
        self.binary = preflight(ROOT)[0]

    def replay(self, value):
        result = subprocess.run(
            [self.binary, "--clickstack-bootstrap-replay"],
            input=json.dumps({"responses": value}),
            text=True,
            capture_output=True,
            timeout=10,
            check=True,
            env={},
        )
        return json.loads(result.stdout)

    def test_registration_and_retained_login_keep_same_receipts(self):
        for exists in (False, True):
            value = responses()
            value["installation-before"]["body"] = json.dumps(
                {"isTeamExisting": exists}
            )
            result = self.replay(value)
            self.assertEqual(result["outcome"], {"passed": True})
            self.assertEqual(len(result["published"]), 9)
            self.assertEqual(
                result["published"]["native-auth.json"], value["native-auth"]
            )

    def test_partial_or_failed_bootstrap_never_publishes_pass(self):
        for name, change in (
            ("ready", {"status": 503}),
            ("native-auth", {"cookies": []}),
            ("sources", {"status": 403}),
            ("collector-health", {"status": 503}),
        ):
            with self.subTest(name=name):
                value = responses()
                value[name].update(change)
                result = self.replay(value)
                self.assertFalse(result["outcome"]["passed"])
                self.assertNotIn("status.json", result["published"])
        value = responses()
        del value["collector-health"]
        self.assertFalse(self.replay(value)["outcome"]["passed"])
        value = responses()
        value["ingress-auth"]["unauthorized"]["status"] = 200
        result = self.replay(value)
        self.assertFalse(result["outcome"]["passed"])
        self.assertIn("ingress-auth.json", result["published"])

    def test_malformed_native_shapes_fail_closed(self):
        for key, item in (
            ("status", True),
            ("status", 200.0),
            ("cookies", "sid=oops"),
            ("body", None),
        ):
            value = responses()
            value["ready"][key] = item
            result = self.replay(value)
            self.assertFalse(result["outcome"]["passed"])

    def test_active_cli_uses_exact_private_context_and_fixed_endpoints(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve() / "clickstack"
            (root / "deploy").mkdir(parents=True)
            (root / "results").mkdir()
            (root / "deploy/lab.json").write_bytes(
                (ROOT / "deploy/lab.json").read_bytes()
            )
            (root / "results/kubeconfig").write_text("owned fake private configuration")
            (root.parent / "deployment-tools").mkdir()
            (root.parent / "deployment-tools/evidence_check.py").write_bytes(
                (ROOT / "scripts/evidence_check.py").read_bytes()
            )
            (root / "scripts").mkdir()
            (root / "scripts/bootstrap.py").write_bytes(
                (ROOT / "scripts/bootstrap.py").read_bytes()
            )
            command = root / "kubectl"
            command.write_text(
                f"""#!{sys.executable}
import json,sys,os
from pathlib import Path
root=Path(__file__).parent
args=sys.argv[1:]
assert args[:8]==["--kubeconfig",str(root/"results/bootstrap"/("a"*32)/"kubeconfig"),"--context","kind-clickstack-incident","--namespace","incident-lab","--cache-dir",str(root/"results/bootstrap"/("a"*32)/"cache")]
assert not os.environ.get("HOME") and not os.environ.get("AWS_PROFILE")
with (root/"commands.jsonl").open("a") as f:f.write(json.dumps(args)+"\\n")
args=args[8:]
if args[0]=="rollout":print("rollout complete")
elif args[0]=="get":print(json.dumps({{"items":[{{"metadata":{{"name":"clickstack-app-fixture"}}}}]}}))
else:
 url=args[9]
 key={{"http://127.0.0.1:8000/installation":"installation-before","http://127.0.0.1:8000/register/password":"native-auth","http://clickstack-collector:13133/":"collector-health"}}.get(url,url.rsplit("/",1)[-1])
 values=json.loads((root/"responses.json").read_text())
 if url=="http://clickstack-collector:4318/v1/logs":value=values["ingress-auth"]["authorized" if args[13] else "unauthorized"]
 else:value=values[key]
 if values.get("__cleanup_loss") and url=="http://clickstack-collector:4318/v1/logs" and args[13]:Path(sys.argv[2]).unlink()
 print(json.dumps(value))
"""
            )
            command.chmod(0o700)
            (root / "responses.json").write_text(json.dumps(responses()))
            attempt = "a" * 32
            result = subprocess.run(
                [self.binary, "--clickstack-bootstrap"],
                cwd=root,
                input=json.dumps(
                    {
                        "attempt": attempt,
                        "kubectl": str(command),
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
            self.assertEqual(result.returncode, 0, result.stderr)
            published = root / "results/bootstrap" / attempt
            self.assertTrue(
                json.loads((published / "status.json").read_text())[
                    "native_bootstrap_passed"
                ]
            )
            self.assertFalse((published / "kubeconfig").exists())
            commands = [
                json.loads(line)[8:]
                for line in (root / "commands.jsonl").read_text().splitlines()
            ]
            registration = next(
                c for c in commands if "http://127.0.0.1:8000/register/password" in c
            )
            self.assertEqual(
                json.loads(registration[11]),
                {
                    "email": "incident@example.test",
                    "password": "Local-Incident-P4ssword!",
                    "confirmPassword": "Local-Incident-P4ssword!",
                },
            )
            self.assertTrue(
                all(
                    (published / ("command-%03d.stdout" % i)).exists()
                    for i in range(1, 11)
                )
            )

            failed = responses()
            failed["ready"]["status"] = 503
            (root / "responses.json").write_text(json.dumps(failed))
            # A new attempt is isolated; let the fake derive its private path
            # from the explicitly supplied cache/config arguments.
            command.write_text(command.read_text().replace('("a"*32)', '("b"*32)'))
            result = subprocess.run(
                [self.binary, "--clickstack-bootstrap"],
                cwd=root,
                input=json.dumps(
                    {
                        "attempt": "b" * 32,
                        "kubectl": str(command),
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
            self.assertNotEqual(result.returncode, 0)
            failure = root / "results/bootstrap" / ("b" * 32)
            self.assertFalse((failure / "kubeconfig").exists())
            self.assertTrue((failure / "failure.json").is_file())
            self.assertFalse((failure / "status.json").exists())
            self.assertEqual(
                (root / "results/kubeconfig").read_text(),
                "owned fake private configuration",
            )

            changed = responses()
            changed["__cleanup_loss"] = True
            (root / "responses.json").write_text(json.dumps(changed))
            command.write_text(command.read_text().replace('("b"*32)', '("c"*32)'))
            result = subprocess.run(
                [self.binary, "--clickstack-bootstrap"],
                cwd=root,
                input=json.dumps(
                    {
                        "attempt": "c" * 32,
                        "kubectl": str(command),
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
            self.assertNotEqual(result.returncode, 0)
            failed_cleanup = root / "results/bootstrap" / ("c" * 32)
            self.assertFalse((failed_cleanup / "status.json").exists())
            self.assertIn(
                "cleanup failed",
                json.loads((failed_cleanup / "failure.json").read_text())["error"],
            )


class StreamingResponse(unittest.TestCase):
    @unittest.skipUnless(shutil.which("node"), "optional host Node script control")
    def test_exact_embedded_script_limits_bytes_before_stream_exhaustion(self):
        source = (ROOT / "report-tool/src/bootstrap.rs").read_text()
        script = re.search(r'const SCRIPT: &str = r#"(.*?)"#;', source, re.S).group(1)
        cases = [
            ({"chunks": []}, ""),
            ({"no_body": True}, ""),
            ({"chunks": [[239], [187, 191, 226], [130, 172, 240, 159]]}, "€\ufffd"),
            ({"repeat": 16, "chunk_bytes": 65536}, "x" * 1048576),
            ({"repeat": 16, "unicode": True}, "é" * 524288),
            ({"repeat": 10000, "chunk_bytes": 65536, "oversized": True}, None),
            ({"repeat": 10000, "unicode": True, "oversized": True}, None),
        ]
        for specification, expected in cases:
            with self.subTest(specification=specification):
                harness = (
                    "const specification="
                    + json.dumps(specification)
                    + ";\n"
                    + r"""
import assert from 'node:assert/strict';
let index=0,cancelled=false,released=false;
const total=specification.repeat??specification.chunks?.length??0;
const mockReader={
  async read(){
    if(index===total)return {done:true};
    const value=specification.repeat
      ? (specification.unicode?Buffer.from('é'.repeat(32768)):Buffer.alloc(specification.chunk_bytes,120))
      : new Uint8Array(specification.chunks[index]);
    index++;return {done:false,value};
  },
  async cancel(){cancelled=true;},
  releaseLock(){released=true;},
};
globalThis.fetch=async()=>({status:200,body:specification.no_body?null:{getReader:()=>mockReader},headers:{getSetCookie:()=>[]}});
process.on('exit',()=>{
  if(specification.oversized){assert.equal(index,17);assert.equal(cancelled,true);assert.ok(index<total);}
  else assert.equal(cancelled,false);
  assert.equal(released,!specification.no_body);
});
"""
                )
                result = subprocess.run(
                    [
                        shutil.which("node"),
                        "--input-type=module",
                        "-e",
                        harness + script,
                        "http://mock.invalid",
                        "GET",
                        "null",
                        "",
                        "",
                    ],
                    text=True,
                    capture_output=True,
                    timeout=10,
                    env={},
                )
                if expected is None:
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("Oversized native API response", result.stderr)
                    self.assertNotIn("AssertionError", result.stderr)
                    self.assertEqual(result.stdout, "")
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(
                        json.loads(result.stdout),
                        {"status": 200, "body": expected, "cookies": []},
                    )


def private_configuration():
    context = "kind-clickstack-incident"
    return {
        "contexts": [
            {"name": context, "context": {"cluster": context, "user": context}}
        ],
        "clusters": [
            {
                "name": context,
                "cluster": {
                    "server": "https://127.0.0.1:40001",
                    "certificate-authority-data": "local-ca",
                },
            }
        ],
        "users": [
            {
                "name": context,
                "user": {
                    "client-certificate-data": "local",
                    "client-key-data": "local",
                },
            }
        ],
    }


class HostLaunch(unittest.TestCase):
    def setUp(self):
        from unittest.mock import patch
        import os

        self.enterContext(patch.dict(os.environ, {"INCIDENT_LAB_DIR": str(ROOT)}))

    def test_missing_checker_and_foreign_owner_block_before_native_bootstrap(self):
        import types
        from unittest.mock import Mock, patch
        import bootstrap
        import evidence_check as gate

        before = (Path("/fake/reporter"), "source", "binary")
        configuration = private_configuration()
        lab = types.ModuleType("lab")
        lab.ROOT = ROOT
        lab.KUBECTL = ["kubectl", "--context", "kind-clickstack-incident"]
        lab.run = Mock(
            return_value=types.SimpleNamespace(stdout=json.dumps(configuration))
        )
        lab.node = Mock(side_effect=RuntimeError("Foreign kind node"))
        with patch.dict(sys.modules, {"lab": lab}), patch.object(
            gate, "digest", return_value="config"
        ), patch.object(gate.subprocess, "run") as native:
            with patch.object(gate, "preflight", side_effect=RuntimeError("stale")):
                with self.assertRaisesRegex(RuntimeError, "stale"):
                    bootstrap.bootstrap()
                lab.node.assert_not_called()
            with patch.object(gate, "preflight", return_value=before):
                with self.assertRaisesRegex(RuntimeError, "Foreign"):
                    bootstrap.bootstrap()
            native.assert_not_called()

    def test_credential_plugins_are_rejected_before_owner_or_api_requests(self):
        import types
        from unittest.mock import Mock, patch
        import bootstrap
        import evidence_check as gate

        lab = types.ModuleType("lab")
        lab.ROOT = ROOT
        lab.KUBECTL = ["kubectl"]
        configuration = private_configuration()
        configuration["users"][0]["user"] = {"exec": {"command": "foreign"}}
        lab.run = Mock(
            return_value=types.SimpleNamespace(stdout=json.dumps(configuration))
        )
        lab.node = Mock()
        with patch.dict(sys.modules, {"lab": lab}), patch.object(
            gate, "digest", return_value="config"
        ), patch.object(
            gate, "preflight", return_value=(Path("/fake"), "source", "binary")
        ), patch.object(
            gate.subprocess, "run"
        ) as native:
            with self.assertRaisesRegex(RuntimeError, "client-certificate"):
                bootstrap.bootstrap()
            native.assert_not_called()
            lab.node.assert_not_called()

    def test_proxy_or_external_ca_refused_before_owner_or_native_api(self):
        import types
        from unittest.mock import Mock, patch
        import evidence_check as gate

        for key, value in [
            ("proxy-url", "http://127.0.0.1:1"),
            ("certificate-authority", "/external/ca.pem"),
            ("insecure-skip-tls-verify", True),
        ]:
            configuration = private_configuration()
            configuration["clusters"][0]["cluster"][key] = value
            lab = types.ModuleType("lab")
            lab.ROOT = ROOT
            lab.KUBECTL = ["kubectl"]
            lab.node = Mock()
            lab.run = Mock(
                return_value=types.SimpleNamespace(stdout=json.dumps(configuration))
            )
            with patch.dict(sys.modules, {"lab": lab}), patch.object(
                gate, "preflight", return_value=(Path("/fake"), "source", "binary")
            ), patch.object(gate, "digest", return_value="config"), patch.object(
                gate.subprocess, "run"
            ) as native:
                with self.assertRaisesRegex(RuntimeError, "embedded CA"):
                    gate.launch_bootstrap(ROOT, "clickstack")
                lab.node.assert_not_called()
                native.assert_not_called()

    def test_environment_or_imported_lab_mismatch_refused_before_config(self):
        import types
        import os
        from unittest.mock import Mock, patch
        import evidence_check as gate

        with patch.dict(
            os.environ, {"INCIDENT_LAB_DIR": str(ROOT.parent / "signoz")}
        ), patch.object(gate, "preflight") as preflight:
            with self.assertRaisesRegex(RuntimeError, "INCIDENT_LAB_DIR"):
                gate.launch_bootstrap(ROOT, "clickstack")
            preflight.assert_not_called()
        lab = types.ModuleType("lab")
        lab.ROOT = ROOT.parent / "signoz"
        lab.KUBECTL = ["kubectl"]
        lab.run = Mock()
        lab.node = Mock()
        with patch.dict(sys.modules, {"lab": lab}), patch.object(
            gate, "preflight", return_value=(Path("/fake"), "source", "binary")
        ):
            with self.assertRaisesRegex(RuntimeError, "Imported lab"):
                gate.launch_bootstrap(ROOT, "clickstack")
            lab.run.assert_not_called()
            lab.node.assert_not_called()
