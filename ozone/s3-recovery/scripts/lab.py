"""Ozone lab: example-owned local lab."""

import hashlib
import json
import os
from pathlib import Path
import sys
import time
from compose_lab import (
    RESULTS,
    ROLES,
    ROOT,
    admin,
    command,
    compose,
    no_actors,
    owner,
    save,
)
from diagnostics import (
    reconfigure_before_input,
    recover_direct_memory,
    replica_check,
    rolling_restart_metadata,
)
from evidence import reconcile_unacknowledged, verify_all
from lifecycle import (
    bootstrap,
    finish_workload,
    native_cgroups,
    provision,
)
from scenarios import scenario
from teardown import destroy_infrastructure


def main():
    action = sys.argv[1]
    if action == "recover-direct-memory":
        recover_direct_memory()
    elif action == "reconfigure-before-input":
        reconfigure_before_input()
    elif action == "docker-up":
        bootstrap()
    elif action == "check":
        contract = json.loads((ROOT / "config/backend-contract.json").read_text())
        if contract["replication"] != {
            "type": "RATIS",
            "factor": "THREE",
            "bucket_layout": "OBJECT_STORE",
        }:
            raise RuntimeError("Controller requires the declared RATIS/THREE contract")
        compose("--profile", "tools", "config", "--quiet")
        inputs = [
            Path("Cargo.toml"),
            Path("Cargo.lock"),
            Path("Dockerfile"),
            Path(".dockerignore"),
            *sorted(Path("object-workload/src").glob("*.rs")),
        ]
        names = [
            (
                str(p.relative_to("object-workload"))
                if str(p).startswith("object-workload/")
                else str(p)
            )
            for p in inputs
        ]
        expected = "".join(
            f"{hashlib.sha256((ROOT / 'object-workload' / name).read_bytes()).hexdigest()}  {name}\n"
            for name in names
        )
        actual = command(
            [
                "docker",
                "run",
                "--pull",
                "never",
                "--rm",
                "--network",
                "none",
                "ozone-object-workload:local",
                "source",
            ],
            capture=True,
            check=False,
        )
        if actual.returncode or actual.stdout != expected:
            compose("build", "verifier")
            actual = command(
                [
                    "docker",
                    "run",
                    "--pull",
                    "never",
                    "--rm",
                    "--network",
                    "none",
                    "ozone-object-workload:local",
                    "source",
                ],
                capture=True,
            )
        if actual.stdout != expected:
            raise RuntimeError("Built image source hash differs from checkout")
        (ROOT / ".build/image-source.sha256").write_text(actual.stdout)
    elif action == "up":
        provision()
        if (RESULTS / "control-case").exists():
            print(verify_all())
        else:
            for journal in sorted((RESULTS / "cases").glob("*/writer.jsonl")):
                reconcile_unacknowledged(journal.parent)
            scenario("healthy", int(os.environ.get("CONTROL_OBJECTS", "32")))
    elif action == "replica-check":
        replica_check()
    elif action == "rolling-restart":
        rolling_restart_metadata()
    elif action in ("om-failover", "datanode-loss"):
        owner()
        no_actors()
        verify_all()
        scenario(action, int(os.environ.get("OBJECTS", "512")))
    elif action == "test":
        owner()
        no_actors()
        before = native_cgroups()
        proof = verify_all()
        after = native_cgroups()
        save(
            RESULTS / f"native-verification-io-{time.time_ns()}.json",
            {
                "scope": "Direct native cgroup disk counters across fresh full ACK readback; separate from fault-window counters",
                "before": before,
                "after": after,
                "source_proof": proof,
            },
        )
        print(proof)
    elif action == "down":
        finish_workload()
    elif action == "docker-down":
        destroy_infrastructure()
    elif action == "status":
        owner()
        compose("ps", "--all")
        print(admin("admin", "om", "roles", "--service-id", "omservice", "--json"))
    elif action == "cli":
        owner()
        compose("run", "--rm", "--no-deps", "admin", "bash")
    elif action == "preserve-stop":
        owner()
        no_actors()
        compose("stop", *ROLES)
    else:
        raise RuntimeError("This lifecycle stage is not implemented yet")


if __name__ == "__main__":
    RESULTS.mkdir(exist_ok=True)
    lock = RESULTS / "controller-lock"
    lock.mkdir()
    try:
        main()
    finally:
        lock.rmdir()
