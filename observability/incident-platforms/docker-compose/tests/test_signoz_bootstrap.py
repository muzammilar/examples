"""Actual native command path with disposable CLI replies; never contacts Docker."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import platform_bootstrap as native

ROLES = [
    ("signoz-clickhouse", 4_000_000_000, 7 * 2**30),
    ("signoz-keeper", 500_000_000, 512 * 2**20),
    ("signoz-postgres", 500_000_000, 512 * 2**20),
    ("signoz-app", 1_500_000_000, 2 * 2**30),
    ("signoz-collector", 1_500_000_000, 2 * 2**30),
]
MOUNTS = [
    ("signoz-clickhouse", "signoz-clickhouse", "/var/lib/clickhouse"),
    ("signoz-keeper", "signoz-keeper", "/var/lib/clickhouse-keeper"),
    ("signoz-keeper-image-data", "signoz-keeper", "/var/lib/clickhouse"),
    ("signoz-postgres", "signoz-postgres", "/var/lib/postgresql/data"),
    ("signoz-collector", "signoz-collector", "/var/tmp"),
]
FAKE = r"""
import json,os,sys
from pathlib import Path
root=Path(os.environ['PLATFORM_BOOTSTRAP_ROOT']);s=json.loads((root/'fake.json').read_text());a=sys.argv[1:];mode=s.get('mode','')
with (root/'calls.jsonl').open('a') as f:f.write(json.dumps({'args':a,'platform':os.environ['PLATFORM'],'ingress':os.environ['INGRESS_MODE']})+'\n')
def emit(v):print(json.dumps(v))
def row(role):
 i=s['roles'].index(role);cpu,mem=s['budgets'][role]
 return {'Id':str(i+1)*64,'Image':'sha256:'+'b'*64,'Config':{'Image':s['configuration']['services'][role]['image'],'Labels':{'com.docker.compose.project':s['project'],'com.docker.compose.service':role,'com.docker.compose.project.working_dir':str(root) if mode!='foreign' else '/foreign'}},'State':{'Running':True,'Paused':False,'ExitCode':0,'Pid':100+i,'StartedAt':'2026-11-30T00:00:00Z'},'HostConfig':{'NanoCpus':cpu,'Memory':mem},'Mounts':[{'Type':'volume','Name':s['project']+'_'+key,'Destination':dest,'RW':True} for key,r,dest in s['mounts'] if r==role]}
if 'compose' not in a:
 if 'volume' in a:
  v=a[a.index('volume')+1:]
  if v[0]=='ls':print('\n'.join(s['project']+'_'+v[0] for v in s['mounts']))
  else:emit([{'Name':v[-1],'Labels':{}}])
 elif 'image' in a:
  if a[-1].endswith(':local'):emit([{'Id':'sha256:'+('c' if mode=='stale-helper' else 'b')*64}])
 elif 'inspect' in a:emit([row(s['roles'][int(a[-1][0])-1])])
 elif 'logs' in a:
  if mode=='diagnostic-fail':print('x'* (4*1024*1024+1));sys.exit(42)
  print('preserved diagnostic')
 elif 'ps' in a and '--filter' in a and mode!='detached':print('\n'.join(str(i+1)*64 for i in range(5)))
 sys.exit(0)
i=a.index('compose')+1
while i<len(a) and a[i] in ['--project-name','--project-directory','--env-file','--file']:i+=2
v=a[i:]
if '--mode=manifest' in v:pass
elif '--mode=filesystem' in v:emit({'filesystem_available_bytes':12*2**30})
elif 'config' in v:
 if mode=='config-fail':sys.exit(42)
 emit(s['configuration'])
elif v[0]=='build':
 if mode=='build-fail':sys.exit(42)
 print('built helper')
elif v[0]=='up':(root/'up-called').touch()
elif v[0]=='ps':
 if v[-1] in s['roles']:print(row(v[-1])['Id'])
elif v[-1]=='signoz-migrator':
 if mode=='migration-fail':print('retained failed migration');sys.exit(42)
 print('migrated')
elif 'pg_isready' in v:print('accepting connections')
elif 'psql' in v:print('16.16\non\non')
elif 'clickhouse-keeper-client' in v:print('keeper ready')
elif 'clickhouse-client' in v:print('{"version()":"26.11.4.11"}' if v[-1].startswith('SELECT version') else '{"database":"signoz","name":"logs","engine":"MergeTree"}')
elif 'wget' in v:print('{"status":"ok"}')
else:raise Exception(v)
"""


@unittest.skipUnless(
    os.getenv("SIGNOZ_BOOTSTRAP_TEST_REQUIRED") == "1",
    "Run make check-signoz-bootstrap",
)
class SigNozStartup(unittest.TestCase):
    def setUp(self):
        native.preflight()
        self.fixture()

    def fixture(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve() / "docker-compose"
        self.root.mkdir()
        (self.root / "compose.yaml").write_text("services: {}\n")
        (self.root / "docker").mkdir()
        (self.root / "docker/Dockerfile.signoz-clickhouse").write_text(
            "# disposable build reply\n"
        )
        self.program = self.root / "fake-docker"
        self.program.write_text(f"#!{sys.executable}\n" + FAKE)
        self.program.chmod(0o700)
        services = {
            r: {"image": "public.invalid/" + r + "@sha256:" + "a" * 64}
            for r, _, _ in ROLES
        }
        services["signoz-clickhouse"] = {
            "image": "obs-incident-platforms-signoz-clickhouse:local",
            "build": {
                "context": str(self.root / "docker"),
                "dockerfile": "Dockerfile.signoz-clickhouse",
            },
        }
        services["signoz-migrator"] = {"image": services["signoz-collector"]["image"]}
        self.state = {
            "project": "obs-incident-platforms",
            "roles": [r for r, _, _ in ROLES],
            "budgets": {r: [c, m] for r, c, m in ROLES},
            "mounts": MOUNTS,
            "configuration": {
                "services": services,
                "volumes": {
                    k: {"name": "obs-incident-platforms_" + k} for k, _, _ in MOUNTS
                },
            },
        }

    def run_native(self, **changes):
        self.state.update(changes)
        (self.root / "fake.json").write_text(json.dumps(self.state))
        request = {
            "docker": str(self.program),
            "endpoint": "unix:///synthetic.sock",
            "project": self.state["project"],
            "uid": os.getuid(),
            "attempt": "a" * 32,
            "sources": {},
            "ingress_mode": self.state.get("ingress", "native"),
        }
        result = subprocess.run(
            [native.BINARY, "signoz-bootstrap"],
            cwd=self.root,
            env={},
            input=json.dumps(request),
            text=True,
            capture_output=True,
            timeout=30,
        )
        self.directory = self.root / "results/platforms/signoz/bootstrap" / ("a" * 32)
        self.calls = [
            json.loads(v) for v in (self.root / "calls.jsonl").read_text().splitlines()
        ]
        return result

    def test_complete_actual_command_path_retains_native_only_scope(self):
        result = self.run_native()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            json.loads((self.directory / "status.json").read_text())[
                "workload_qualified"
            ],
            False,
        )
        args = [v["args"] for v in self.calls]
        self.assertTrue(any("build" in v and "signoz-clickhouse" in v for v in args))
        self.assertTrue(any("signoz-migrator" in v and "--name" in v for v in args))
        for call in self.calls:
            if "compose" in call["args"]:
                self.assertIn(str(self.root / "compose.yaml"), call["args"])
                self.assertIn("/dev/null", call["args"])
                self.assertEqual(call["platform"], "signoz")

    def test_persistent_queue_uses_only_its_actual_project_and_override(self):
        self.state["project"] = "obs-incident-platforms-signoz-persistent-queue"
        for k, _, _ in MOUNTS:
            self.state["configuration"]["volumes"][k]["name"] = (
                self.state["project"] + "_" + k
            )
        path = self.root / "deploy/signoz/persistent-queue/compose.yaml"
        path.parent.mkdir(parents=True)
        path.write_text("services: {}\n")
        result = self.run_native(ingress="persistent-queue")
        self.assertEqual(result.returncode, 0, result.stderr)
        for v in self.calls:
            if "compose" in v["args"]:
                self.assertIn(str(path), v["args"])
                self.assertEqual(v["ingress"], "persistent-queue")

    def test_foreign_and_detached_state_refuse_before_start(self):
        for mode in ["foreign", "detached", "config-fail", "build-fail"]:
            with self.subTest(mode=mode):
                # Each attempt has an exclusive ID; use independent fixture roots.
                if mode != "foreign":
                    self.fixture()
                result = self.run_native(mode=mode)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse((self.root / "up-called").exists())

    def test_migration_failure_preserves_logs_and_cannot_start_app(self):
        result = self.run_native(mode="migration-fail")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("retain all native state", result.stderr)
        self.assertIn(
            "retained failed migration", (self.directory / "migration.log").read_text()
        )
        self.assertFalse(
            json.loads((self.directory / "status.json").read_text())[
                "native_bootstrap_passed"
            ]
        )
        self.assertFalse(
            any(v["args"][-1] == "signoz-app" and "up" in v["args"] for v in self.calls)
        )

    def test_local_helper_image_replacement_cannot_pass(self):
        result = self.run_native(mode="stale-helper")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("current local build", result.stderr)
        self.assertFalse(
            json.loads((self.directory / "status.json").read_text())[
                "native_bootstrap_passed"
            ]
        )

    def test_diagnostic_capture_failure_cannot_leave_passing_status(self):
        result = self.run_native(mode="diagnostic-fail")
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(
            json.loads((self.directory / "status.json").read_text())[
                "native_bootstrap_passed"
            ]
        )
