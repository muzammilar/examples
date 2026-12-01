"""Summarize observed native outcomes and resource bounds without performance ranking."""

import json
import os
from pathlib import Path
import re
import tempfile

from job_evidence import JobEvidence

ROOT = Path(__file__).resolve().parents[1]
RESULTS = ROOT / "results"


def load(name):
    return json.loads((RESULTS / name).read_text())


def receipt(log):
    for line in (RESULTS / log).read_text().splitlines():
        if line.startswith('{"mode":'):
            return json.loads(line)
    raise ValueError(f"No native receipt in {log}")


def summarize(history, evidence):
    path = RESULTS / history
    if path.name != history or not path.is_file() or path.resolve() != path:
        raise ValueError("Expected a local Flink history")
    return evidence.check("resources", name=history, history=path.read_text())


def publish(report):
    target = ROOT / ".build/qualification.json"
    if target.parent.resolve() != target.parent or target.is_symlink():
        raise ValueError("Expected local report output")
    with tempfile.NamedTemporaryFile(
        mode="w", prefix=".qualification-", dir=target.parent, delete=False
    ) as output:
        temporary = Path(output.name)
        try:
            json.dump(report, output, indent=2)
            output.write("\n")
            output.flush()
            os.fsync(output.fileno())
            os.replace(temporary, target)
        finally:
            temporary.unlink(missing_ok=True)
    return target


def main():
    evidence = JobEvidence()
    combined = load("task-recovery-receipt.json")
    clean = receipt("test-clean-capacity.log")
    logs = (RESULTS / "combined-recovery-manager.log").read_text()
    durations = [
        int(value) for value in re.findall(r"checkpointDuration=(\d+) ms", logs)
    ]
    # The retained runs bind the deployed source versions recorded at execution.
    historical = json.loads((ROOT / "reports/INITIAL_RESULTS.json").read_text())
    report = {
        "date": "2026-11-26",
        "classification": "functional-and-recovery-diagnostics",
        "engine": "Flink 2.3.0",
        "operator": "1.16.1",
        "seaweedfs": "4.55",
        "docker_environment": load("docker-environment.json"),
        "current_client_server_versions": load(
            "kubernetes-version-supported-client.json"
        ),
        "clean_corrected_capacity": {
            "native_result": clean,
            "readback": load("verification.json"),
            "native_final_checkpoints": next(
                value["counts"]
                for key, value in load("clean-native-job.json").items()
                if key.endswith("/checkpoints")
            ),
            "failed_checkpoint_cause": "Checkpoint triggered before all required tasks were running; native startup attempt rejected.",
            "storage_allocated_bytes": int(
                (RESULTS / "clean-storage-final.txt").read_text().split()[0]
            )
            * 1024,
            "observations": summarize(clean["history"], evidence),
        },
        "combined_worker_and_storage_recovery": {
            "native_result": combined,
            "readback": load("combined-verification.json"),
            "capacity_failure": "Four 64 MiB SeaweedFS volume slots exhausted; master reported no writable/free volumes while TCP readiness remained true.",
            "recovery": "Increase volume.max from 4 to 32, restart only SeaweedFS on the same retained PVC. No Flink reset or input reload.",
            "longest_completed_checkpoint_ms": max(durations),
            "storage_allocated_bytes_after_recovery": int(
                (RESULTS / "combined-storage-final.txt").read_text().split()[0]
            )
            * 1024,
            "observations": summarize(combined["history"], evidence),
        },
        "repeated_setup": load("repeat-setup-proof.json"),
        "deployed_source_matches": load("running-source-proof.json"),
        "source_sha256": historical["source_sha256"],
        "limitations": [
            "No comparative performance benchmark or production-readiness qualification.",
            "Initial controls used host kubectl 1.34.1 against server 1.37.0, outside supported skew. Example-local 1.37.3 was then used for repeated setup, completion/readback and teardown.",
            "Combined run is worker Pod loss plus storage-capacity intervention; 327 seconds is not an isolated worker-failover RTO.",
            "Clean corrected-capacity run injected no fault; one startup checkpoint failed before tasks were ready.",
            "Initial Docker capacity attempt reached 99 MiB free; own cluster teardown and separately authorized unused-build-cache cleanup preceded successful retries.",
            "Resource deltas miss work outside sample windows; peak cgroup counters include container lifetime, not only the observation phase.",
            "Detailed network accounting, device latency/queue depth, controller/control-plane overhead and short-lived oracle CPU remain incomplete.",
            "CSV reference gzip is not native object-store compression. Allocated storage includes obsolete checkpoint chunks and metadata; compaction was not tested.",
            "One VM/failure domain, one non-HA S3 dependency; no external live ACK witness, scale/savepoint round trip, manager HA, independent restore or node/disk-loss qualification.",
            "Admission webhook disabled in initial profile. TCP Pod readiness does not detect exhausted writable volume slots; up additionally requires an exact S3 write/read/delete probe.",
        ],
    }
    target = publish(report)
    print(
        json.dumps(
            {
                "report": str(target.relative_to(ROOT)),
                "clean_rows": report["clean_corrected_capacity"]["readback"]["orders"],
                "combined_checkpoint_max_ms": max(durations),
            }
        )
    )


if __name__ == "__main__":
    main()
