"""Whole native startup against disposable CLI/API responses; no Docker daemon."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import platform_bootstrap as native

ROLES = [
    ("clickstack-clickhouse", 4_000_000_000, 7 * 2**30),
    ("clickstack-mongo", 1_000_000_000, 2**30),
    ("clickstack-app", 1_500_000_000, 2 * 2**30),
    ("clickstack-collector", 1_500_000_000, 2 * 2**30),
]
MOUNTS = [
    ("clickstack-clickhouse", "clickstack-clickhouse", "/var/lib/clickhouse"),
    ("clickstack-mongo", "clickstack-mongo", "/data/db"),
    ("clickstack-mongo-config", "clickstack-mongo", "/data/configdb"),
    ("clickstack-supervisor", "clickstack-collector", "/etc/otel/supervisor-data"),
]
FAKE = r"""
import json,os,sys
from pathlib import Path
root=Path(os.environ['PLATFORM_BOOTSTRAP_ROOT']);s=json.loads((root/'fake.json').read_text());a=sys.argv[1:]
with (root/'calls.jsonl').open('a') as f:f.write(json.dumps({'args':a,'platform':os.environ['PLATFORM'],'ingress':os.environ['INGRESS_MODE']})+'\n')
def emit(value):print(json.dumps(value))
def row(role):
 i=s['roles'].index(role);cpu,memory=s['budgets'][role]
 return {'Id':str(i+1)*64,'Image':'sha256:'+'b'*64,'Name':'/'+role,'Config':{'Image':s['configuration']['services'][role]['image'],'Labels':{'com.docker.compose.project':s['project'],'com.docker.compose.service':role,'com.docker.compose.project.working_dir':str(root) if s.get('mode')!='foreign' and not(s.get('mode')=='late-foreign' and (root/'api-done').exists()) else '/another/checkout'}},'HostConfig':{'NanoCpus':cpu,'Memory':memory},'State':{'Running':True,'Paused':False,'ExitCode':0,'Pid':100+i,'StartedAt':'2026-11-30T00:00:00Z'},'Mounts':[{'Type':'volume','Name':s['project']+'_'+key,'Destination':dest,'RW':True} for key,r,dest in s['mounts'] if r==role]}
if 'compose' not in a:
 if 'volume' in a:
  v=a[a.index('volume')+1:]
  if v[0]=='ls':print('\n'.join(s['project']+'_'+m[0] for m in s['mounts']))
  else:
   name=v[-1];labels={}
   if s.get('mode')=='detached-owned':labels['lab.incident-platforms.clickstack-checkout']=str(root)
   emit([{'Name':name,'Labels':labels}])
 elif 'image' in a:sys.exit(0)
 elif 'logs' in a:print('retained diagnostics')
 elif 'inspect' in a:emit([row(s['roles'][int(a[-1][0])-1])])
 elif 'ps' in a:
  if '--filter' in a and s.get('mode') not in ['detached','detached-owned']:print('\n'.join(str(i+1)*64 for i in range(4)))
 else:raise Exception(a)
 sys.exit(0)
i=a.index('compose')+1
while i<len(a) and a[i].startswith('--'):
 if a[i] in ['--project-name','--project-directory','--env-file','--file']:i+=2
 else:break
v=a[i:]
if '--mode=manifest' in v:pass
elif '--mode=filesystem' in v:emit({'filesystem_available_bytes':s.get('capacity',12*2**30)})
elif 'config' in v:
 if s.get('mode')=='config-exit':sys.exit(42)
 emit(s['configuration'])
elif v[0]=='ps':
 role=v[-1]
 if role in s['roles']:print(row(role)['Id'])
elif v[0]=='up':(root/'up-called').touch()
elif 'clickhouse-client' in v:
 print('{"version()":"26.11.4.11"}' if v[-1].startswith('SELECT') else '{"name":"otel_logs"}')
elif 'mongosh' in v:emit({'version':'9.0','ping':{'ok':1}})
elif 'node' in v:
 url,method,body,cookie,token=v[-5:];status=200;cookies=[];text='{}'
 if url.endswith('/installation'):text=json.dumps({'isTeamExisting':s.get('existing',False)})
 elif url.endswith('/password'):cookies=['session=local-only; Path=/']
 elif url.endswith('/v1/logs'):
  status=200 if token else 401
  if token:(root/'api-done').touch()
 if s.get('mode')=='bad-api' and url.endswith('/installation'):text='invalid-json'
 if s.get('mode')=='empty-ready' and url.endswith('/ready'):sys.exit(42)
 emit({'status':status,'body':text,'cookies':cookies})
else:raise Exception(v)
"""


def enabled():
    return os.environ.get("CLICKSTACK_BOOTSTRAP_TEST_REQUIRED") == "1" or (
        os.environ.get("PLATFORM") == "clickstack" and native.BINARY.is_file()
    )


@unittest.skipUnless(enabled(), "Run make check-clickstack-bootstrap")
class ClickStackStartup(unittest.TestCase):
    def setUp(self):
        native.preflight()
        temporary = self.enterContext(tempfile.TemporaryDirectory())
        self.root = Path(temporary).resolve() / "docker-compose"
        self.root.mkdir()
        (self.root / "compose.yaml").write_text("services: {}\n")
        self.program = self.root / "fake-docker"
        self.program.write_text(f"#!{sys.executable}\n" + FAKE)
        self.program.chmod(0o700)
        self.state = {
            "project": "obs-incident-platforms",
            "roles": [v[0] for v in ROLES],
            "budgets": {role: [cpu, memory] for role, cpu, memory in ROLES},
            "mounts": MOUNTS,
            "configuration": {
                "services": {
                    role: {"image": "public.invalid/" + role + "@sha256:" + "a" * 64}
                    for role, _, _ in ROLES
                },
                "volumes": {
                    key: {"name": "obs-incident-platforms_" + key}
                    for key, _, _ in MOUNTS
                },
            },
        }

    def run_native(self, **changes):
        self.state.update(changes)
        (self.root / "fake.json").write_text(json.dumps(self.state))
        request = dict(
            docker=str(self.program),
            endpoint="unix:///synthetic.sock",
            project=self.state["project"],
            uid=os.getuid(),
            attempt="a" * 32,
            sources={},
            ingress_mode=self.state.get("ingress", "native"),
        )
        result = subprocess.run(
            [native.BINARY, "clickstack-bootstrap"],
            cwd=self.root,
            env={},
            input=json.dumps(request),
            text=True,
            capture_output=True,
            timeout=30,
        )
        self.directory = (
            self.root / "results/platforms/clickstack/bootstrap" / ("a" * 32)
        )
        self.calls = [
            json.loads(v) for v in (self.root / "calls.jsonl").read_text().splitlines()
        ]
        return result

    def test_native_registration_is_metadata_only_and_explicitly_scoped(self):
        result = self.run_native()
        self.assertEqual(result.returncode, 0, result.stderr)
        status = json.loads((self.directory / "status.json").read_text())
        self.assertTrue(status["native_metadata_bootstrap_passed"])
        self.assertFalse(status["workload_qualified"])
        self.assertTrue((self.directory / "clickstack-app.log").is_file())
        for call in self.calls:
            if "compose" in call["args"]:
                self.assertIn(str(self.root / "compose.yaml"), call["args"])
                self.assertIn(str(self.root), call["args"])
                self.assertIn("/dev/null", call["args"])
                self.assertEqual(call["platform"], "clickstack")

    def test_persistent_queue_and_existing_team_keep_their_original_project(self):
        self.state["project"] = "obs-incident-platforms-clickstack-persistent-queue"
        for key, _, _ in MOUNTS:
            self.state["configuration"]["volumes"][key]["name"] = (
                self.state["project"] + "_" + key
            )
        path = self.root / "deploy/clickstack/persistent-queue/compose.yaml"
        path.parent.mkdir(parents=True)
        path.write_text("services: {}\n")
        result = self.run_native(ingress="persistent-queue", existing=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        for call in self.calls:
            if "compose" in call["args"]:
                self.assertIn(str(path), call["args"])
                self.assertIn(self.state["project"], call["args"])
                self.assertEqual(call["ingress"], "persistent-queue")
        self.assertTrue(
            any(
                v["args"][-5].endswith("/login/password")
                for v in self.calls
                if "node" in v["args"]
            )
        )

    def test_foreign_checkout_refuses_before_start(self):
        result = self.run_native(mode="foreign")
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.root / "up-called").exists())

    def test_unlabeled_detached_volume_refuses_without_deleting_it(self):
        result = self.run_native(mode="detached")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("volume ownership", result.stderr)
        self.assertFalse((self.root / "up-called").exists())
        self.assertFalse(
            any("rm" in v["args"] and "volume" in v["args"] for v in self.calls)
        )

    def test_matching_detached_volume_label_allows_retained_start(self):
        result = self.run_native(mode="detached-owned")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_nonzero_configuration_refuses_before_start(self):
        result = self.run_native(mode="config-exit")
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.root / "up-called").exists())

    def test_malformed_probe_keeps_failure_and_diagnostics(self):
        result = self.run_native(mode="bad-api")
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(
            json.loads((self.directory / "status.json").read_text())[
                "native_metadata_bootstrap_passed"
            ]
        )
        self.assertTrue((self.directory / "clickstack-app.log").is_file())

    def test_diagnostic_owner_failure_cannot_leave_passing_status(self):
        result = self.run_native(mode="late-foreign")
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(
            json.loads((self.directory / "status.json").read_text())[
                "native_metadata_bootstrap_passed"
            ]
        )

    def test_changed_budget_prevents_native_probes(self):
        self.state["budgets"]["clickstack-mongo"][0] += 1
        result = self.run_native()
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(
            json.loads((self.directory / "status.json").read_text())[
                "native_metadata_bootstrap_passed"
            ]
        )
        self.assertFalse(any("node" in v["args"] for v in self.calls))

    def test_small_disk_refuses_before_backend_start(self):
        result = self.run_native(capacity=7 * 2**30)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.root / "up-called").exists())
        self.assertFalse((self.directory / "status.json").exists())

    def test_exited_cli_leader_cannot_leave_a_late_background_writer(self):
        self.program.write_text(
            f"#!{sys.executable}\n"
            "import os,time\nfrom pathlib import Path\n"
            "root=Path(os.environ['PLATFORM_BOOTSTRAP_ROOT'])\n"
            "(root/'calls.jsonl').write_text('{}\\n')\n"
            "pid=os.fork()\n"
            "if pid==0:\n"
            " os.close(1);os.close(2);time.sleep(.6)\n"
            " (root/'child-after-return').write_text('escaped')\n"
            " os._exit(0)\n"
            "print('retained leader output',flush=True)\n"
            "os._exit(42)\n"
        )
        result = self.run_native()
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue((self.directory / "failure.json").is_file())
        self.assertIn(
            "retained leader output",
            (self.directory / "command-001.stdout").read_text(),
        )
        time.sleep(0.9)
        self.assertFalse((self.root / "child-after-return").exists())

    @unittest.skipUnless(
        shutil.which("node"), "Node is unavailable for the disposable fetch mock"
    )
    def test_api_body_limit_is_enforced_while_streaming(self):
        source = (native.SOURCE / "src/clickstack.rs").read_text()
        script = re.search(r'pub const REQUEST: &str = r#"(.*?)"#;', source, re.S)[1]
        mock = """let n=0;globalThis.fetch=async()=>({status:200,headers:{getSetCookie:()=>[]},body:{getReader:()=>({read:async()=>({done:++n>8,value:new Uint8Array(300000)}),cancel:async()=>console.error('cancelled at '+n)})}});"""
        result = subprocess.run(
            [
                shutil.which("node"),
                "--input-type=module",
                "-e",
                mock + script,
                "http://loopback.invalid/",
                "GET",
                "null",
                "",
                "",
            ],
            env={},
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("cancelled at 4", result.stderr)
        self.assertIn("Oversized native API response", result.stderr)
        self.assertEqual(result.stdout, "")

    @unittest.skipUnless(
        shutil.which("node"), "Node is unavailable for the disposable fetch mock"
    )
    def test_streamed_empty_and_split_utf8_keep_text_semantics(self):
        source = (native.SOURCE / "src/clickstack.rs").read_text()
        script = re.search(r'pub const REQUEST: &str = r#"(.*?)"#;', source, re.S)[1]
        for data, expected in [
            (b"", ""),
            ("a☃é".encode(), "a☃é"),
            (b"\xef\xbb\xbfabc", "abc"),
        ]:
            chunks = [list(data[:2]), list(data[2:5]), list(data[5:])]
            mock = (
                "const fixtureChunks="
                + json.dumps(chunks)
                + ";let n=0;globalThis.fetch=async()=>({status:200,headers:{getSetCookie:()=>[]},body:{getReader:()=>({read:async()=>n<fixtureChunks.length?{done:false,value:new Uint8Array(fixtureChunks[n++])}:{done:true}})}});"
            )
            result = subprocess.run(
                [
                    shutil.which("node"),
                    "--input-type=module",
                    "-e",
                    mock + script,
                    "http://loopback.invalid/",
                    "GET",
                    "null",
                    "",
                    "",
                ],
                env={},
                capture_output=True,
                text=True,
                timeout=10,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(
                json.loads(result.stdout), dict(status=200, body=expected, cookies=[])
            )
