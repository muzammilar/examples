"""Native etcd hashes at one revision that is current on all three members."""

import json
import os
import subprocess
from pathlib import Path


REPORTER = (
    Path(__file__).absolute().parents[1]
    / ".build/report-curator/debug/seaweedfs-saved-report"
)


def reporter():
    if not REPORTER.is_file() or REPORTER.resolve() != REPORTER:
        raise RuntimeError("Run make build-report-native before running native checks")
    return REPORTER


def evaluate(mode, evidence):
    command = [str(reporter()), mode]
    result = subprocess.run(
        command,
        input=json.dumps(evidence, allow_nan=False),
        text=True,
        capture_output=True,
        timeout=30,
        env={},
    )
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Metadata audit failed")
    return json.loads(result.stdout)


def main():
    reporter()
    endpoints = ",".join(f"http://etcd{i}:2379" for i in range(3))
    base = [
        "docker",
        "compose",
        "--project-name",
        os.environ.get("COMPOSE_PROJECT_NAME", "seaweedfs-s3-cluster"),
        "exec",
        "-T",
        "etcd0",
        "/usr/local/bin/etcdctl",
        "--endpoints=" + endpoints,
    ]
    status = json.loads(
        subprocess.check_output(
            base + ["endpoint", "status", "-w", "json"], text=True, timeout=30
        )
    )
    revision = evaluate("metadata-revision", status)
    hashes = json.loads(
        subprocess.check_output(
            base + ["endpoint", "hashkv", "--rev=" + str(revision), "-w", "json"],
            text=True,
            timeout=30,
        )
    )
    proof = evaluate("metadata-proof", {"status": status, "native": hashes})
    root = Path(os.environ.get("RESULTS_DIR", "results/recovery"))
    (root / "metadata-audit.json").write_text(
        json.dumps(proof, indent=2) + "\n"
    )
    print("Three etcd members match at current revision", revision, flush=True)


if __name__ == "__main__":
    main()
