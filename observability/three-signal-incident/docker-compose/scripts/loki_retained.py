"""Frozen-source Loki audit, with one optional native query-window/restart variant."""

import argparse
import fcntl
import hashlib
import os
import re
import subprocess
import time
import uuid

from lab import ROOT, assert_source, command, save, select_backend, tool, verify
from experiments import running_actors

# This investigation intentionally names the original failed source history.
ORIGINAL_CASE = "9bae05ff7ecb4206a821c9cfd82f925d"


def witnesses(case):
    paths = [
        case / "fixture.json",
        *case.glob("grafana/*/requests.jsonl"),
        case / "grafana/fenced.json",
    ]
    paths.extend(case.glob("status.json"))
    return {
        str(p.relative_to(ROOT)): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in paths
    }


def main(extend_window=False, case_id=ORIGINAL_CASE):
    if not re.fullmatch(r"[0-9a-f]{32}", case_id):
        raise ValueError("CASE must name a preserved fenced source history")
    endpoint = subprocess.check_output(
        [
            "docker",
            "context",
            "inspect",
            "--format",
            '{{(index .Endpoints "docker").Host}}',
        ],
        text=True,
    ).strip()
    if not endpoint.startswith("unix://"):
        raise RuntimeError("Local Unix Docker endpoint required")
    os.environ.pop("DOCKER_CONTEXT", None)
    os.environ["DOCKER_HOST"] = endpoint
    if running_actors():
        raise RuntimeError("A live actor prevents a retained-source audit")
    case = ROOT / "results/cases" / case_id
    if not (case / "grafana/fenced.json").exists():
        raise RuntimeError("The original fenced history is required; do not reseed")
    before = witnesses(case)
    path = ROOT / "results/loki-retained-rechecks" / uuid.uuid4().hex
    assert_source(path)
    select_backend("grafana", path)
    if extend_window:
        override = ROOT / "deploy/loki-read-window/compose.yaml"
        changed = command(
            "--file",
            str(ROOT / "compose.yaml"),
            "--file",
            str(override),
            "up",
            "--detach",
            "--no-deps",
            "--pull",
            "never",
            "loki",
        )
        (path / "query-window-restart.log").write_text(changed.stdout + changed.stderr)
        save(
            path / "variant.json",
            {
                "name": "loki-read-window-168h",
                "override_sha256": hashlib.sha256(override.read_bytes()).hexdigest(),
                "scope": "Same retained data; native query-window configuration plus restart, not an isolated one-setting causal proof",
            },
        )
        until = time.monotonic() + 120
        while time.monotonic() < until:
            health = tool("--mode=health", "--backend=grafana", check=False)
            with (path / "variant-health.log").open("a") as log:
                log.write(health.stdout + health.stderr)
            if health.returncode == 0:
                break
            time.sleep(1)
        else:
            raise TimeoutError("Query-window variant did not recover native readiness")
    try:
        value, missing = verify(
            "grafana", case / "fixture.json", case / "grafana", path / "readback.json"
        )
    finally:
        after = witnesses(case)
        save(
            path / "witnesses.json",
            {"before": before, "after": after, "unchanged": before == after},
        )
    no_duplicates = all(
        s["counts"]["duplicate_copies_returned_by_query"] == 0
        for s in value["signals"].values()
    )
    summary = {
        "case": case_id,
        "variant": "loki-read-window-168h" if extend_window else "native",
        "raw_readback": str((path / "readback.json").relative_to(ROOT)),
        "raw_sha256": hashlib.sha256((path / "readback.json").read_bytes()).hexdigest(),
        "source_unchanged": before == after,
        "all_ack_values_present": not missing,
        "no_returned_duplicates": no_duplicates,
        "signals": value["signals"],
        "scope": "One read-only retained-history cut; no source replay/reset. Original failed verdict remains unchanged; missing query results alone do not distinguish physical loss from query/index visibility.",
    }
    for signal in summary["signals"].values():
        for key in ["missing_acknowledged_ids", "unexpected_ids"]:
            ids = signal["counts"].pop(key)
            signal["counts"][key + "_count"] = len(ids)
            signal["counts"][key + "_first_16"] = ids[:16]
            signal["counts"][key + "_last_16"] = ids[-16:]
    save(path / "summary.json", summary)
    print(path)
    if missing or not no_duplicates or before != after:
        raise RuntimeError(
            "Original ACK visibility still fails or source witness changed; data preserved"
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--read-window-168h",
        action="store_true",
        help="Restart only the owned Loki with explicit 168-hour native query windows; no source replay",
    )
    parser.add_argument(
        "--case",
        default=os.environ.get("CASE") or ORIGINAL_CASE,
        help="Preserved source case; defaults to the original failed history, never seeds new data",
    )
    arguments = parser.parse_args()
    with (ROOT / "results/controller.lock").open("a") as lock:
        fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        main(arguments.read_window_168h, arguments.case)
