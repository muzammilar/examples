"""Verify retained member crash and controller restart without reloading data."""

import json
import sys
import subprocess
import time

import kube
import topology
import workload
import readiness
from resource_evidence import ResourceEvidence


def save(path, obj):
    path.write_text(json.dumps(obj, indent=2) + "\n")


def database_pods():
    return [
        pod
        for pod in kube.get("pods")["items"]
        if pod["metadata"].get("labels", {}).get("lab.example/role")
        in ("frontend", "backend")
    ]


def main():
    mode = sys.argv[1]
    if mode not in ("backend", "operator"):
        raise ValueError(mode)
    revision = int(sys.argv[2]) if len(sys.argv) > 2 else 1
    check = ResourceEvidence().recovery
    directory = kube.ROOT / "results" / f"{mode}-recovery-{time.time_ns()}"
    directory.mkdir(parents=True)
    topology.main()
    claims = kube.get("pvc")["items"]
    pods = database_pods()
    save(directory / "before-pods.json", {p["metadata"]["name"]: p for p in pods})
    plan = check("plan", pods=pods, claims=claims)
    save(directory / "before-claims.json", plan["claims"])
    started = time.monotonic()
    restarted = None
    if mode == "operator":
        kube.run("rollout", "restart", "deployment/doris-operator")
        kube.run(
            "rollout",
            "status",
            "deployment/doris-operator",
            "--timeout=180s",
            timeout=195,
        )
    else:
        selected = plan["selected"]
        victim, node, identifier = selected["name"], selected["worker"], selected["id"]
        # Target the native containerd task from the Pod's exact runtime ID.
        # API deletion alone does not prove that the old process was fenced.
        native = json.loads(
            subprocess.check_output(
                ["docker", "exec", node, "crictl", "inspect", identifier],
                text=True,
                timeout=30,
            )
        )
        save(directory / "before-native-container.json", native)
        check("cri", selected=selected, status=native["status"])
        injection = subprocess.run(
            [
                "docker",
                "exec",
                node,
                "ctr",
                "--namespace",
                "k8s.io",
                "tasks",
                "kill",
                "--signal",
                "SIGKILL",
                identifier,
            ],
            capture_output=True,
            text=True,
            timeout=30,
        )
        save(
            directory / "injection.json",
            {
                "pod": victim,
                "pod_uid": selected["uid"],
                "container_id": selected["container"],
                "exit_code": injection.returncode,
                "stdout": injection.stdout,
                "stderr": injection.stderr,
            },
        )
        if injection.returncode:
            raise RuntimeError("Doris backend SIGKILL failed; see injection.json")
        deadline = time.monotonic() + 180
        while time.monotonic() < deadline:
            obj = kube.get("pod", victim)
            save(directory / ("observation-" + str(time.time_ns()) + ".json"), obj)
            proof = check("restarted", selected=selected, pod=obj)
            if proof is not None:
                restarted = proof["member"]
                save(directory / "native-crash-proof.json", proof["status"])
                break
            time.sleep(1)
        else:
            raise TimeoutError("No observed SIGKILL and ready restarted container")
    check(
        "retained",
        before=plan["before"],
        before_claims=plan["claims"],
        restarted=restarted,
        pods=database_pods(),
        claims=kube.get("pvc")["items"],
    )
    readiness.main()
    for replica in range(3):
        workload.execute("verify", revision, replica)
    topology.main()
    save(
        directory / "result.json",
        {
            "passed": True,
            "mode": mode,
            "elapsed_s": time.monotonic() - started,
            "revision": revision,
            "input_reloaded": False,
            "database_pod_and_pvc_uids_unchanged": True,
            "scope": "Quiesced retained data; no continuous external writer or availability/RPO qualification",
        },
    )
    print(json.dumps({"recovery": mode, "passed": True, "evidence": str(directory)}))


if __name__ == "__main__":
    main()
