"""Declarative disruption budgets, real peer partitions, cgroup pressure and upgrade."""

from concurrent.futures import ThreadPoolExecutor
import hashlib
import ipaddress
import json
import subprocess
import sys
import time
from urllib.parse import quote

from live_observer import LiveObserver
from operator_state import disruption_state
from runtime import (
    KUBE,
    ROOT,
    kubectl,
    now,
    pods,
    query,
    ready,
    wait_cluster,
    wait_progress,
)

mode = sys.argv[1]
if mode not in ("pdb", "drain", "partition", "oom", "cpu", "upgrade"):
    raise ValueError(mode)
case = "k8s-" + mode + "-" + now().strftime("%Y%m%dT%H%M%S")


def apply(objects):
    subprocess.run(
        [*KUBE, "apply", "-f", "-"],
        input=json.dumps({"apiVersion": "v1", "kind": "List", "items": objects}),
        text=True,
        check=True,
        timeout=60,
    )


def disruption_budgets():
    objects = []
    for kind, name, minimum in (
        ("statefulset", "telemetry-datanode", 2),
        ("deployment", "telemetry-meta", 2),
        ("deployment", "telemetry-frontend", 1),
    ):
        controller = json.loads(kubectl("get", kind, name, "-o", "json", capture=True))
        objects.append(
            {
                "apiVersion": "policy/v1",
                "kind": "PodDisruptionBudget",
                "metadata": {"name": name, "namespace": "greptime-lab"},
                "spec": {
                    "minAvailable": minimum,
                    "selector": controller["spec"]["selector"],
                },
            }
        )
    apply(objects)


if mode == "pdb":
    disruption_budgets()
    raise SystemExit(0)


def run(*args, capture=False, timeout=180):
    return subprocess.run(
        list(args), text=True, capture_output=capture, timeout=timeout, check=True
    ).stdout


def owned_node(name):
    node = json.loads(run("docker", "inspect", name, capture=True))[0]
    if node["Config"]["Labels"].get("io.x-k8s.kind.cluster") != "greptime-operator":
        raise RuntimeError("refusing foreign kind node")
    return node


def patch(spec):
    kubectl(
        "patch",
        "greptimedbcluster",
        "telemetry",
        "--type=merge",
        "-p",
        json.dumps({"spec": spec}),
    )


def identity(current):
    return disruption_state("identity", pods=current)


def cpu_stat(pod):
    node = pod["spec"]["nodeName"]
    owned_node(node)
    cid = pod["status"]["containerStatuses"][0]["containerID"].split("://", 1)[1]
    info = json.loads(
        run("docker", "exec", node, "crictl", "inspect", cid, capture=True)
    )
    pid = int(info["info"]["pid"])
    membership = run(
        "docker", "exec", node, "cat", f"/proc/{pid}/cgroup", capture=True
    ).strip()
    path = disruption_state(
        "cpu-path", uid=pod["metadata"]["uid"], cid=cid, membership=membership
    )
    stat = run(
        "docker",
        "exec",
        node,
        "cat",
        "/sys/fs/cgroup" + path + "/cpu.stat",
        capture=True,
    )
    quota = run(
        "docker",
        "exec",
        node,
        "cat",
        "/sys/fs/cgroup" + path + "/cpu.max",
        capture=True,
    )
    return disruption_state(
        "cpu-record",
        uid=pod["metadata"]["uid"],
        cid=cid,
        membership=membership,
        stat=stat,
        quota=quota,
    )


def delete_oom_victim(victim, evidence):
    """Delete only the admitted UID; a conflict or timeout leaves this case failed."""
    name, uid = victim["pod"], victim["old_uid"]
    if not isinstance(name, str) or not isinstance(uid, str) or not name or not uid:
        raise RuntimeError("Missing admitted OOM victim identity")
    options = {
        "apiVersion": "v1",
        "kind": "DeleteOptions",
        "preconditions": {"uid": uid},
        "propagationPolicy": "Background",
    }
    evidence.update(pod=name, uid=uid, request=options, state="attempting")
    deadline = time.monotonic() + 120
    try:
        result = subprocess.run(
            [
                *KUBE,
                "delete",
                "--raw",
                "/api/v1/namespaces/greptime-lab/pods/" + quote(name, safe=""),
                "-f",
                "-",
            ],
            input=json.dumps(options),
            text=True,
            capture_output=True,
            timeout=120,
        )
    except subprocess.TimeoutExpired as error:
        evidence["state"] = "ambiguous-timeout"
        evidence["error"] = str(error)
        for name in ("stdout", "stderr"):
            value = getattr(error, name, None)
            evidence[name] = (
                value.decode(errors="replace") if isinstance(value, bytes) else value
            )
        raise
    evidence["response"] = {
        "returncode": result.returncode,
        "stdout": result.stdout,
        "stderr": result.stderr,
    }
    if result.returncode:
        evidence["state"] = "refused-or-ambiguous"
        raise RuntimeError(
            "UID-bound OOM deletion failed; preserve the victim/replacement: "
            + result.stderr
        )
    evidence["state"] = "accepted-awaiting-old-uid-absence"
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            evidence["state"] = "deletion-not-observed"
            raise RuntimeError("Admitted OOM Pod UID did not disappear before deadline")
        current = json.loads(
            kubectl(
                "get",
                "pod",
                name,
                "--ignore-not-found",
                "-o",
                "json",
                capture=True,
                timeout=min(10, remaining),
            )
            or "null"
        )
        if current is not None and (
            not isinstance(current["metadata"]["uid"], str)
            or not current["metadata"]["uid"]
        ):
            raise RuntimeError("Malformed Pod UID during OOM deletion readback")
        if current is None or current["metadata"]["uid"] != uid:
            evidence["state"] = "old-uid-absent"
            evidence["replacement_uid"] = (
                None if current is None else current["metadata"]["uid"]
            )
            return
        time.sleep(min(0.5, max(0, deadline - time.monotonic())))


cr = wait_cluster()
before_pods = pods()
before = identity(before_pods)
original_resources = cr["spec"]["datanode"]["template"]["main"]["resources"]
restore_resources = False
cordoned = None
chain_node, chain = None, None
excluded = set()
proof = {}
reader = LiveObserver(
    case,
    [*KUBE, "exec", "client", "--", "env", "FAULT_CASE=" + case, "client", "watch"],
    ROOT,
)
log = (ROOT / (case + "-load.log")).open("w")
load = subprocess.Popen(
    [*KUBE, "exec", "client", "--", "env", "FAULT_CASE=" + case, "client", "churn"],
    stdout=log,
    stderr=subprocess.STDOUT,
)
try:
    wait_progress(case, load)
    reader.progress()
    reader.mark("operation")
    begin = time.monotonic()
    if mode == "drain":
        disruption_budgets()
        plan = disruption_state("drain", pods=before_pods)
        cordoned = plan["node"]
        owned_node(cordoned)
        excluded = set(plan["affected"])
        proof["drained_node"] = cordoned
        proof["affected_pods"] = plan["affected"]
        kubectl(
            "drain",
            cordoned,
            "--ignore-daemonsets",
            "--delete-emptydir-data",
            "--timeout=120s",
        )
        wait_progress(case, load, after=now())
        budgets = json.loads(
            kubectl("get", "pdb", "telemetry-datanode", "-o", "json", capture=True)
        )
        disruption_state("budget", pdb=budgets)
        victim = next(
            p
            for p in pods()
            if p["metadata"]["name"].startswith("telemetry-datanode-") and ready(p)
        )
        eviction = {
            "apiVersion": "policy/v1",
            "kind": "Eviction",
            "metadata": {
                "name": victim["metadata"]["name"],
                "namespace": "greptime-lab",
            },
        }
        path = (
            "/api/v1/namespaces/greptime-lab/pods/"
            + victim["metadata"]["name"]
            + "/eviction"
        )
        rejected = subprocess.run(
            [*KUBE, "create", "--raw", path, "-f", "-"],
            input=json.dumps(eviction),
            text=True,
            capture_output=True,
            timeout=30,
        )
        proof["unsafe_eviction"] = {
            "returncode": rejected.returncode,
            "stdout": rejected.stdout,
            "stderr": rejected.stderr,
            "pdb": budgets,
        }
        disruption_state(
            "eviction", returncode=rejected.returncode, stderr=rejected.stderr
        )
        current = json.loads(
            kubectl(
                "get", "pod", victim["metadata"]["name"], "-o", "json", capture=True
            )
        )
        disruption_state(
            "protected-survivor",
            before=victim["metadata"]["uid"],
            after=current["metadata"]["uid"],
        )
        kubectl("uncordon", cordoned)
        cordoned = None
    elif mode == "partition":
        region = query(
            "SELECT region_id,peer_addr FROM information_schema.region_peers WHERE table_name='fleet_load' ORDER BY region_id"
        )[0]
        address = str(ipaddress.ip_address(region[1].split(":")[0]))
        target = next(p for p in before_pods if p["status"].get("podIP") == address)
        chain_node = target["spec"]["nodeName"]
        owned_node(chain_node)
        chain = "GTLAB_" + hashlib.sha256(case.encode()).hexdigest()[:10]
        run("docker", "exec", chain_node, "iptables", "-N", chain)
        run("docker", "exec", chain_node, "iptables", "-I", "FORWARD", "1", "-j", chain)
        run(
            "docker",
            "exec",
            chain_node,
            "iptables",
            "-A",
            chain,
            "-s",
            address,
            "-p",
            "tcp",
            "-m",
            "multiport",
            "--dports",
            "3002,4001",
            "-j",
            "DROP",
        )
        run(
            "docker",
            "exec",
            chain_node,
            "iptables",
            "-A",
            chain,
            "-d",
            address,
            "-p",
            "tcp",
            "--dport",
            "4001",
            "-j",
            "DROP",
        )
        proof["partitioned_region"] = region
        proof["partitioned_pod"] = target["metadata"]["name"]
        time.sleep(60)
        counters = run(
            "docker",
            "exec",
            chain_node,
            "iptables",
            "-L",
            chain,
            "-n",
            "-v",
            "-x",
            capture=True,
        )
        proof["drop_counters"] = counters
        disruption_state("partition", counters=counters)
        proof["regions_during_partition"] = query(
            "SELECT table_name,region_id,peer_id,status FROM information_schema.region_peers"
        )
        run("docker", "exec", chain_node, "iptables", "-D", "FORWARD", "-j", chain)
        run("docker", "exec", chain_node, "iptables", "-F", chain)
        run("docker", "exec", chain_node, "iptables", "-X", chain)
        chain = None
    elif mode in ("oom", "cpu"):
        excluded = {
            p["metadata"]["name"]
            for p in before_pods
            if p["metadata"]["name"].startswith("telemetry-datanode-")
        }
        resources = json.loads(json.dumps(original_resources))
        if mode == "oom":
            proof["oom_prefault"] = before
            resources["requests"]["memory"] = "32Mi"
            resources["limits"]["memory"] = "64Mi"
        else:
            resources["requests"]["cpu"] = "100m"
            resources["limits"]["cpu"] = "100m"
        restore_resources = True
        patch({"datanode": {"template": {"main": {"resources": resources}}}})
        proof["injected_resources"] = resources
        if mode == "oom":
            deadline = time.monotonic() + 180
            while time.monotonic() < deadline:
                proof["oom_snapshot"] = pods()
                oom = disruption_state(
                    "oom",
                    pods=proof["oom_snapshot"],
                    before=before,
                    resources=resources,
                )
                if oom:
                    proof["oom_evidence"] = oom
                    break
                time.sleep(1)
            else:
                raise RuntimeError(
                    "bounded container memory limit did not produce proven OOMKilled"
                )
        else:
            wait_cluster()
            targets = [
                p
                for p in pods()
                if p["metadata"]["name"].startswith("telemetry-datanode-")
            ]
            first = {p["metadata"]["name"]: cpu_stat(p) for p in targets}
            # The 1k-row/s witness alone does not saturate 100m. Two bounded
            # high-cardinality analytical readers exercise the actual data path.
            fixture = json.loads((ROOT / "fixture.json").read_text())
            expected = fixture["series"] * fixture["points"]
            deadline = time.monotonic() + 30
            sql = "SELECT count(*) FROM (SELECT host,greptime_timestamp FROM fleet_load GROUP BY host,greptime_timestamp)"

            def analytical_reader():
                samples = []
                while time.monotonic() < deadline:
                    started = time.monotonic()
                    try:
                        result = json.loads(
                            kubectl(
                                "exec",
                                "client",
                                "--",
                                "client",
                                "sql",
                                sql,
                                capture=True,
                                timeout=20,
                            )
                        )
                    except (
                        subprocess.CalledProcessError,
                        subprocess.TimeoutExpired,
                    ) as error:
                        samples.append(
                            {
                                "outcome": "error",
                                "seconds": time.monotonic() - started,
                                "error": str(error),
                            }
                        )
                    else:
                        if result != [[expected]]:
                            raise RuntimeError(
                                "CPU-pressure analytics returned wrong baseline count"
                            )
                        samples.append(
                            {"outcome": "ok", "seconds": time.monotonic() - started}
                        )
                return samples

            with ThreadPoolExecutor(max_workers=2) as pool:
                readers = [pool.submit(analytical_reader) for _ in range(2)]
                proof["analytical_reads"] = [
                    sample for future in readers for sample in future.result()
                ]
            disruption_state("analytics", reads=proof["analytical_reads"])
            second = {p["metadata"]["name"]: cpu_stat(p) for p in targets}
            proof["cpu_before"], proof["cpu_after"] = first, second
            disruption_state("cpu-complete", before=first, after=second)
        patch({"datanode": {"template": {"main": {"resources": original_resources}}}})
        if mode == "oom":
            # StatefulSet rollback can retain an unready pod from the bad revision.
            # Recreate only proven OOM victims after the restored template is visible.
            deadline = time.monotonic() + 90
            while time.monotonic() < deadline:
                stateful = json.loads(
                    kubectl(
                        "get",
                        "statefulset",
                        "telemetry-datanode",
                        "-o",
                        "json",
                        capture=True,
                    )
                )
                actual = stateful["spec"]["template"]["spec"]["containers"][0][
                    "resources"
                ]
                if actual == original_resources:
                    break
                time.sleep(1)
            else:
                raise RuntimeError("restored resource template was not reconciled")
            proof["oom_rollback_snapshot"] = pods()
            recreated = disruption_state(
                "rollback",
                pods=proof["oom_rollback_snapshot"],
                resources=original_resources,
                before=before,
                injected_resources=resources,
            )
            proof["rollback_oom_plan"] = recreated
            deletions = proof["rollback_oom_deletions"] = []
            for victim in recreated:
                evidence = {}
                deletions.append(evidence)
                delete_oom_victim(victim, evidence)
            proof["rollback_oom_pod_recreation"] = recreated
        restore_resources = False
    else:
        if cr["spec"]["version"] != "v1.3.0":
            raise RuntimeError(
                "upgrade requires a fresh fixture initialized on v1.3.0; never downgrade populated data"
            )
        excluded = {
            p["metadata"]["name"]
            for p in before_pods
            if p["metadata"]["name"].startswith(
                ("telemetry-datanode-", "telemetry-meta-", "telemetry-frontend-")
            )
        }
        run("docker", "pull", "greptime/greptimedb:v1.3.1", timeout=300)
        run(sys.executable, 'scripts/load_image.py', "greptime/greptimedb:v1.3.1", timeout=600)
        # SetDefaults derives spec.version from base.main.image in operator 1.3.0.
        patch(
            {
                "version": "v1.3.1",
                "base": {"main": {"image": "docker.io/greptime/greptimedb:v1.3.1"}},
            }
        )
        proof["upgrade_path"] = "v1.3.0 -> v1.3.1; pinned forward patch upgrade"
    wait_cluster()
    after_pods = pods()
    after = identity(after_pods)
    proof["unchanged_survivors"] = disruption_state(
        "survivors", before=before, after=after, excluded=sorted(excluded)
    )
    if mode == "upgrade":
        proof["upgraded_roles"] = disruption_state("upgrade", pods=after_pods)
    wait_progress(case, load, after=now())
    reader.mark("after")
    reader.progress()
    (ROOT / ("stop-" + case)).touch()
    if load.wait(timeout=150) != 0:
        raise RuntimeError("producer failed")
    observations = reader.finish()
    run("make", "test", timeout=300)
    report = {
        "case": case,
        "transition_and_verification_seconds": time.monotonic() - begin,
        "proof": proof,
        "observations": observations,
        "reconciliation": json.loads((ROOT / "recovery-history.json").read_text()),
        "native_regions": query(
            "SELECT table_name,region_id,peer_id,status FROM information_schema.region_peers"
        ),
    }
    (ROOT / (case + "-result.json")).write_text(json.dumps(report, indent=2) + "\n")
except Exception as error:
    (ROOT / (case + "-failure.json")).write_text(
        json.dumps({"case": case, "error": str(error), "proof": proof}, indent=2) + "\n"
    )
    raise
finally:
    if cordoned:
        kubectl("uncordon", cordoned)
    if chain:
        for arguments in (("-D", "FORWARD", "-j", chain), ("-F", chain), ("-X", chain)):
            subprocess.run(
                ["docker", "exec", chain_node, "iptables", *arguments],
                check=False,
                timeout=20,
            )
    if restore_resources:
        patch({"datanode": {"template": {"main": {"resources": original_resources}}}})
    (ROOT / ("stop-" + case)).touch()
    try:
        load.wait(timeout=30)
    except subprocess.TimeoutExpired:
        load.terminate()
        load.wait(timeout=10)
    reader.close()
    log.close()
