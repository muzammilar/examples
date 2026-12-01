"""Require live voting members and three current replica records per tablet."""

import csv
import io
import json
from pathlib import Path
import subprocess

from resource_evidence import ResourceEvidence

COMPOSE = ["docker", "compose", "--project-name", "doris-replicated-orders"]


def query(sql):
    text = subprocess.check_output(
        [
            *COMPOSE,
            "exec",
            "-T",
            "fe1",
            "mysql",
            "--batch",
            "--raw",
            "-h127.0.0.1",
            "-P9030",
            "-uroot",
            "-e",
            sql,
        ],
        text=True,
    )
    reader = csv.DictReader(io.StringIO(text), delimiter="\t")
    names = reader.fieldnames
    if not names or len(names) != len(set(names)):
        raise RuntimeError("invalid or duplicate native SQL columns")
    rows = list(reader)
    if any(None in row or None in row.values() for row in rows):
        raise RuntimeError("truncated or overlong native SQL row")
    return rows


def main():
    checker = ResourceEvidence()
    frontends = query("SHOW FRONTENDS")
    backends = query("SHOW BACKENDS")
    replicas = query("SHOW TABLETS FROM lab.orders")
    Path("results").mkdir(exist_ok=True)
    observed = {"frontends": frontends, "backends": backends, "replicas": replicas}
    path = Path("results/native-topology.json")
    path.write_text(json.dumps(observed, indent=2) + "\n")
    print(json.dumps(checker.check("topology", path=path)))


if __name__ == "__main__":
    main()
