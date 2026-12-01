"""Observe native job state; optionally kill a worker after a completed checkpoint."""

import datetime
import json
import os
from pathlib import Path
import subprocess
import sys
import time
from urllib.parse import quote

from job_evidence import JobEvidence

ROOT = Path(__file__).resolve().parents[1]
CTX = "kind-flink-kubernetes-operator"
ENV = dict(os.environ, KUBECONFIG=str(ROOT / "results/kubeconfig"))
KUBE = [str(ROOT / "results/tools/kubectl"), "--context", CTX, "-n", "flink-lab"]


def call(*args, data=None):
    return subprocess.check_output(
        [*KUBE, *args], input=data, env=ENV, text=True, timeout=60
    )


def rest(path):
    code = (
        "import urllib.request; print(urllib.request.urlopen("
        + repr("http://orders-rest:8081" + path)
        + ", timeout=5).read().decode())"
    )
    return json.loads(call("exec", "object-verifier", "--", "python", "-c", code))


def delete_worker(path, victim, started):
    name, uid = victim["pod"], victim["uid"]
    request = {
        "apiVersion": "v1",
        "kind": "DeleteOptions",
        "gracePeriodSeconds": 0,
        "preconditions": {"uid": uid},
    }
    evidence = {**victim, "request": request}
    # Preserve the intent even if the API response is lost. Never retry by name.
    with path.with_suffix(".fault.json").open("x") as stream:
        json.dump(evidence, stream)
        stream.write("\n")
        stream.flush()
        os.fsync(stream.fileno())
    call(
        "delete",
        "--raw",
        "/api/v1/namespaces/flink-lab/pods/" + quote(name, safe=""),
        "-f",
        "-",
        data=json.dumps(request),
    )
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        remaining = call("get", "pod", name, "--ignore-not-found", "-o", "json").strip()
        if not remaining or json.loads(remaining)["metadata"]["uid"] != uid:
            return {**victim, "elapsed_s": time.monotonic() - started}
        time.sleep(1)
    raise TimeoutError("Flink worker deletion did not remove the admitted UID")


def main():
    mode = sys.argv[1]
    if mode not in ("test", "task-recovery"):
        raise ValueError(mode)
    native = JobEvidence() if mode == "task-recovery" else None
    fault = None
    restored_seen = None
    restored_after_fault = False
    started = time.monotonic()
    path = ROOT / "results" / (mode + ".jsonl")
    # A new attempt gets a new history, never overwrites a prior failed attempt.
    path = path.with_name(f"{mode}-{time.time_ns()}.jsonl")
    with path.open("x") as stream:
        while time.monotonic() - started < 900:
            obj = json.loads(call("get", "flinkdeployment", "orders", "-o", "json"))
            job = obj.get("status", {}).get("jobStatus", {})
            state = job.get("state")
            pods = json.loads(call("get", "pods", "-o", "json"))
            observation = {
                "ts": datetime.datetime.now(datetime.timezone.utc).isoformat(),
                "elapsed_s": time.monotonic() - started,
                "job": obj.get("status", {}),
                "pods": pods,
            }
            # cgroup counters retain CPU seconds, memory bytes and per-device byte/IO counts.
            counters = {}
            for pod in pods["items"]:
                if pod.get("status", {}).get("phase") != "Running":
                    continue
                name = pod["metadata"]["name"]
                result = subprocess.run(
                    [
                        *KUBE,
                        "exec",
                        name,
                        "--",
                        "sh",
                        "-c",
                        "for f in cpu.stat memory.current memory.peak io.stat; do echo $f; cat /sys/fs/cgroup/$f; done",
                    ],
                    env=ENV,
                    text=True,
                    capture_output=True,
                    timeout=15,
                )
                counters[name] = {
                    "code": result.returncode,
                    "out": result.stdout,
                    "err": result.stderr,
                }
            observation["cgroups"] = counters
            if state == "RUNNING":
                checkpoints = None
                try:
                    checkpoints = rest(f"/jobs/{job['jobId']}/checkpoints")
                except subprocess.CalledProcessError as error:
                    # Preserve transport failures while the engine restarts; terminal native state still gates.
                    observation["rest_error"] = str(error)
                if checkpoints is not None:
                    observation["checkpoints"] = checkpoints
                    restored_seen = max(
                        restored_seen or 0, checkpoints["counts"].get("restored", 0)
                    )
                    if (
                        native
                        and fault is None
                        and checkpoints["counts"]["completed"] >= 1
                    ):
                        manager = json.loads(
                            call("get", "deployment", "orders", "-o", "json")
                        )
                        victim = native.check(
                            "victim",
                            job=job,
                            pods=pods,
                            checkpoints=checkpoints,
                            manager=manager["metadata"],
                        )
                        fault = delete_worker(path, victim, started)
                        observation["injection"] = fault
                    elif native and fault is not None:
                        delta = native.check(
                            "restoration", job=job, fault=fault, checkpoints=checkpoints
                        )
                        restored_after_fault |= delta["recovered"]
            stream.write(json.dumps(observation) + "\n")
            stream.flush()
            if state == "FINISHED":
                if native:
                    if fault is None:
                        raise RuntimeError("Job finished before fault injection")
                    if job["jobId"] != fault["job_id"]:
                        raise RuntimeError(
                            "Flink job identity changed after worker loss"
                        )
                    if not restored_after_fault:
                        final_checkpoints = rest(f"/jobs/{job['jobId']}/checkpoints")
                        delta = native.check(
                            "restoration",
                            job=job,
                            fault=fault,
                            checkpoints=final_checkpoints,
                        )
                        restored_seen = delta["restored"]
                        if not delta["recovered"]:
                            raise RuntimeError(
                                "No new native checkpoint restoration after worker loss"
                            )
                receipt = {
                    "mode": mode,
                    "native_checkpoint_restores": restored_seen,
                    "native_state": state,
                    "fault": fault,
                    "elapsed_s": time.monotonic() - started,
                    "history": path.name,
                }
                (ROOT / "results" / f"{mode}-receipt.json").write_text(
                    json.dumps(receipt, indent=2) + "\n"
                )
                print(json.dumps(receipt))
                return
            if state in ("FAILED", "CANCELED"):
                raise RuntimeError(f"Native job {state}; history: {path}")
            time.sleep(5)
    raise TimeoutError(f"Job did not finish within 900 seconds; history: {path}")


if __name__ == "__main__":
    main()
