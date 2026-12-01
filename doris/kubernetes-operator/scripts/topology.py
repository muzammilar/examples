"""Require live voting members and three current replica records per tablet."""

import csv
import io
import json
from pathlib import Path
import time

import kube
from resource_evidence import ResourceEvidence


def query(sql):
    return list(csv.DictReader(io.StringIO(kube.query(sql).stdout), delimiter="\t"))


def pod_placement(items):
    members = []
    for pod in items:
        metadata, spec = pod["metadata"], pod["spec"]
        role = metadata.get("labels", {}).get("lab.example/role")
        if role in {"frontend", "backend"}:
            members.append(
                {
                    "role": role,
                    "name": metadata["name"],
                    "worker": spec["nodeName"],
                    "claims": [
                        volume["persistentVolumeClaim"].get("claimName")
                        for volume in spec.get("volumes", [])
                        if "persistentVolumeClaim" in volume
                    ],
                }
            )
    return members


def main():
    verifier = ResourceEvidence()
    frontends = query("SHOW FRONTENDS")
    backends = query("SHOW BACKENDS")
    replicas = query("SHOW TABLETS FROM lab.orders")
    Path("results").mkdir(exist_ok=True)
    observed = {"frontends": frontends, "backends": backends, "replicas": replicas}
    stamp = time.time_ns()
    (Path("results") / f"native-topology-{stamp}.json").write_text(
        json.dumps(observed, indent=2) + "\n"
    )
    pods = pod_placement(kube.get("pods")["items"])
    (Path("results") / f"native-placement-{stamp}.json").write_text(
        json.dumps(pods, indent=2) + "\n"
    )
    print(json.dumps(verifier.topology({**observed, "pods": pods})))


if __name__ == "__main__":
    main()
