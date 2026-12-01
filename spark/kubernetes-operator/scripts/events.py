"""Bind the injected executor to its native Spark history."""

import datetime
import hashlib
import json
import math
from pathlib import Path
import subprocess
import sys

import kube

SOURCE = kube.ROOT / "event-evidence"
BINARY = kube.ROOT / ".build/event-evidence/spark-event-evidence"


def digest(path):
    if not path.is_file() or path.resolve() != path:
        raise ValueError("Expected local unlinked Spark event evidence")
    return hashlib.sha256(path.read_bytes()).hexdigest()


def identity():
    source = "".join(digest(SOURCE / name) for name in ("CMakeLists.txt", "main.cpp"))
    return hashlib.sha256(source.encode("ascii")).hexdigest(), digest(BINARY)


class EventEvidence:
    def __init__(self):
        self.pin = identity()
        compiled = subprocess.check_output(
            [BINARY, "--source-sha256"], text=True, env={}, timeout=15
        ).strip()
        if compiled != self.pin[0] or identity() != self.pin:
            raise ValueError("Run make build-event-evidence to refresh the checker")

    def check(self, mode, **request):
        if identity() != self.pin:
            raise ValueError("Spark event checker changed before verification")
        result = subprocess.run(
            [BINARY, mode],
            input=json.dumps(request, allow_nan=False),
            text=True,
            env={},
            capture_output=True,
            timeout=90,
        )
        if result.returncode:
            raise ValueError(result.stderr.strip() or "Spark event evidence rejected")
        if identity() != self.pin:
            raise ValueError("Spark event checker changed during verification")
        return json.loads(result.stdout)


def injection_time(path, fault):
    matches = []
    with path.open() as history:
        for line in history:
            record = json.loads(line)
            if record.get("injection") == fault:
                if "injected_at_ms" in fault:
                    stamp = fault["injected_at_ms"]
                    if type(stamp) is not int or stamp <= 0:
                        raise ValueError("Invalid executor fault submission time")
                else:
                    observed = datetime.datetime.fromisoformat(record["utc"])
                    delay = fault["elapsed_s"] - record["elapsed_s"]
                    if observed.tzinfo is None or not math.isfinite(delay) or delay < 0:
                        raise ValueError("Invalid historical executor fault time")
                    stamp = int(
                        (observed + datetime.timedelta(seconds=delay)).timestamp()
                        * 1000
                    )
                matches.append(stamp)
    if len(matches) != 1:
        raise ValueError("Expected one matching executor fault in the writer history")
    return matches[0]


def verify(directory, evidence=None):
    if evidence is None:
        evidence = EventEvidence()
    result = json.loads((directory / "orders-write-result.json").read_text())
    fault = result["fault"]
    if not fault:
        raise ValueError("No recorded active-task executor fault")
    started = injection_time(directory / "orders-write-history.jsonl", fault)
    logs = (directory / "orders-write-driver.log").read_text()
    raw_path = directory / "native-events.jsonl"
    proof_path = directory / "native-fault-proof.json"
    if any(path.exists() or path.is_symlink() for path in (raw_path, proof_path)):
        raise ValueError("Preserve existing Spark event evidence")
    app = evidence.check("application", driver=logs)
    raw = kube.run(
        "exec", "hdfs-tools", "--", "hdfs", "dfs", "-cat", "/lab/events/" + app
    ).stdout
    with raw_path.open("x") as output:
        output.write(raw)
    proof = evidence.check(
        "proof", driver=logs, history=raw, fault=fault, injected_at_ms=started
    )
    with proof_path.open("x") as output:
        json.dump(proof, output, indent=2)
        output.write("\n")
    return proof


if __name__ == "__main__":
    verify(Path(sys.argv[1]))
