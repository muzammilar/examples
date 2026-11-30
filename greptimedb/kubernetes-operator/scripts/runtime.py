"""Shared bounded waits and the external journal for operator experiments."""

from datetime import datetime, timezone
import json
import os
from pathlib import Path
import subprocess
import time

from operator_state import evaluate, request

KUBE = ["kubectl", "--context", "kind-greptime-operator", "--namespace", "greptime-lab"]
ROOT = Path("results")
os.environ["KUBECONFIG"] = str(ROOT.resolve() / "kubeconfig")


def kubectl(*args, capture=False, timeout=180):
    return subprocess.run(
        [*KUBE, *args], check=True, text=True, capture_output=capture, timeout=timeout
    ).stdout


def query(sql):
    return json.loads(
        kubectl("exec", "client", "--", "client", "sql", sql, capture=True)
    )


def records(case):
    path = ROOT / ("fault-" + case + ".jsonl")
    if not path.exists():
        return []
    # The encoder can be observed during its final write; only parse full lines.
    lines = path.read_text().split("\n")[:-1]
    return [json.loads(line) for line in lines]


def wait_progress(case, load, after=None, timeout=300):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if load.poll() is not None:
            raise RuntimeError("producer exited before recovery progress")
        acks = acknowledgement_state("after", case, at=after)
        if len(acks) >= 3:
            if load.poll() is not None:
                raise RuntimeError("producer exited before recovery progress")
            return acks
        time.sleep(1)
    raise RuntimeError("no three new acknowledged batches before recovery deadline")


def acknowledgement_state(mode, case, *, at=None, **fields):
    return request(
        "--acknowledgements",
        mode,
        {
            "journal": str(ROOT.absolute() / ("fault-" + case + ".jsonl")),
            "at": None if at is None else at.isoformat(),
            **fields,
        },
    )


def now():
    return datetime.now(timezone.utc)


def ready(pod):
    return evaluate("ready", pod)


def pods():
    return json.loads(kubectl("get", "pods", "-o", "json", capture=True))["items"]


def desired_pods_match(cr, current):
    return evaluate("desired", {"cr": cr, "pods": current, "controllers": []})


def wait_cluster(timeout=600):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        cr = json.loads(
            kubectl("get", "greptimedbcluster", "telemetry", "-o", "json", capture=True)
        )
        controllers = json.loads(
            kubectl("get", "deployments,statefulsets", "-o", "json", capture=True)
        )["items"]
        current = pods()
        if evaluate("converged", {"cr": cr, "controllers": controllers, "pods": current}):
            native = query("SELECT status FROM information_schema.region_peers")
            if native and all(row[0] == "ALIVE" for row in native):
                wait_baseline()
                return cr
        time.sleep(2)
    raise RuntimeError("desired operator resources and native regions did not converge")


def wait_baseline(timeout=120):
    """Keep the live workload running until every frontend sees the full fixture.

    Native ALIVE metadata does not establish completed replay or correct reads.
    Full value/body reconciliation remains mandatory after the workload stops.
    """
    fixture_path = ROOT / "fixture.json"
    if not fixture_path.exists():
        return
    fixture = json.loads(fixture_path.read_text())
    expected = {
        "fleet_load": fixture["series"] * fixture["points"],
        "events": fixture["logs"],
    }
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        observed = {}
        frontends = [
            p
            for p in pods()
            if p["metadata"]["name"].startswith("telemetry-frontend-") and ready(p)
        ]
        for frontend in frontends:
            name = frontend["metadata"]["name"]
            observed[name] = {}
            for table in expected:
                try:
                    observed[name][table] = json.loads(
                        kubectl(
                            "exec",
                            "client",
                            "--",
                            "env",
                            "GREPTIME=http://" + frontend["status"]["podIP"] + ":4000",
                            "client",
                            "sql",
                            "SELECT count(*) FROM " + table,
                            capture=True,
                            timeout=max(1, min(15, end - time.monotonic())),
                        )
                    )[0][0]
                except (
                    subprocess.CalledProcessError,
                    subprocess.TimeoutExpired,
                    json.JSONDecodeError,
                ) as error:
                    observed[name][table] = str(error)
        (ROOT / "baseline-visibility.json").write_text(
            json.dumps(
                {"at": now().isoformat(), "expected": expected, "frontends": observed},
                indent=2,
            )
            + "\n"
        )
        if len(frontends) == 2 and all(
            counts == expected for counts in observed.values()
        ):
            return
        time.sleep(2)
    raise RuntimeError(
        "baseline incomplete across frontends; see baseline-visibility.json; no data reset performed"
    )
