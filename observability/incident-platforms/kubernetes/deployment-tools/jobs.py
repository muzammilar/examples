"""Example-owned workload Jobs and completion/liveness checks."""

import json
import os
import time
from lab import CONFIG, CLUSTER, ROOT, RESULTS, kubectl, save
from evidence_check import check


def workload_job(
    name,
    arguments,
    *,
    cpu="1",
    memory="512Mi",
    extra_volumes=None,
    extra_mounts=None,
    run_uid=None,
    read_only_evidence=False,
    capabilities=None
):
    # Workloads need case witnesses, never the controller's private kubeconfig
    # or cluster-owner/destruction receipts beside them in results/.
    (RESULTS / "cases").mkdir(exist_ok=True)
    pod = {
        "restartPolicy": "Never",
        "automountServiceAccountToken": False,
        "nodeName": CLUSTER + "-control-plane",
        "terminationGracePeriodSeconds": 45,
        "securityContext": {
            "runAsUser": os.getuid() if run_uid is None else run_uid,
            "runAsGroup": 0,
        },
        "containers": [
            {
                "name": "incident-workload",
                "image": CONFIG["workload_image"],
                "imagePullPolicy": "Never",
                "args": arguments,
                "resources": {
                    "requests": {"cpu": "100m", "memory": "64Mi"},
                    "limits": {"cpu": cpu, "memory": memory},
                },
                "securityContext": {
                    "readOnlyRootFilesystem": True,
                    "allowPrivilegeEscalation": False,
                    "capabilities": {"drop": ["ALL"], "add": capabilities or []},
                },
                "volumeMounts": [
                    {
                        "name": "evidence",
                        "mountPath": "/results/cases",
                        "readOnly": read_only_evidence,
                    },
                    *(extra_mounts or []),
                ],
            }
        ],
        "volumes": [
            {
                "name": "evidence",
                "hostPath": {"path": "/lab-evidence/cases", "type": "Directory"},
            },
            *(extra_volumes or []),
        ],
    }
    specification = {
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": name,
            "labels": {
                "app.kubernetes.io/name": "incident-workload",
                "examples.lab": CLUSTER,
            },
        },
        "spec": {
            "backoffLimit": 0,
            "template": {
                "metadata": {
                    "labels": {
                        "examples.lab": CLUSTER,
                        "app.kubernetes.io/name": "incident-workload",
                    }
                },
                "spec": pod,
            },
        },
    }
    created = json.loads(
        kubectl(
            "create", "--filename=-", "--output=json", input=json.dumps(specification)
        ).stdout
    )
    save(RESULTS / "jobs" / (name + ".json"), created)
    return created


def finish_job(job, destination, *, timeout=900):
    name = job["metadata"]["name"]
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        current = json.loads(kubectl("get", "job", name, "--output=json").stdout)
        state = check(ROOT, "job-state", original=job, current=current)
        if state != "running":
            save(destination.with_suffix(".job.json"), current)
            logs = kubectl("logs", "job/" + name, "--all-containers=true", check=False)
            # Logs address the Job by name. Recheck its UID after capture before
            # returning or publishing that stream as this Job's evidence.
            captured_state = check(
                ROOT,
                "job-state",
                original=job,
                current=json.loads(kubectl("get", "job", name, "--output=json").stdout),
            )
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_text(logs.stdout + logs.stderr)
            if captured_state != state:
                raise RuntimeError(
                    "Workload Job state changed during log capture; preserve "
                    + str(destination)
                )
            if state != "succeeded":
                raise RuntimeError("Workload Job failed; preserve " + str(destination))
            if logs.returncode:
                raise RuntimeError(
                    "Workload Job log capture failed; preserve " + str(destination)
                )
            return
        time.sleep(1)
    raise TimeoutError("Workload Job did not finish; preserve live state: " + name)


def actor_running(job):
    current = json.loads(
        kubectl("get", "job", job["metadata"]["name"], "--output=json").stdout
    )
    state = check(ROOT, "job-state", original=job, current=current)
    if state == "failed":
        raise RuntimeError("Workload failed/changed during recovery")
    return state == "running"
