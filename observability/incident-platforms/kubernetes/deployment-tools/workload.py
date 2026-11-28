"""Example-owned Kubernetes workload Jobs, frozen witnesses and native oracles."""

import json
import sys
import time
import traceback
import uuid

from lab import CONFIG, RESULTS, DOCKER, node, run, save
from jobs import workload_job, finish_job, actor_running
from evidence import (
    cases,
    case_metadata,
    fence,
    audit,
    claim_identities,
    source_proof,
    storage_snapshot,
)
from health import backend_pod, live_ready


def publish_case(kind, requests):
    owned_node = node()
    prior = next((p for p in cases() if case_metadata(p)["kind"] == "control"), None)
    if kind != "control":
        if prior is None:
            raise RuntimeError("Establish the small native control first")
        verify_all()
    path = RESULTS / "cases" / uuid.uuid4().hex
    fixture = {
        "run": path.name,
        "payload_seed": "b4587bd2c2314cc7a7c4062660ad874c",
        "start_ms": int(time.time() - 7200) * 1000,
        "requests": requests,
        "logs_per_request": 100,
        "metric_points": 100,
    }
    save(
        path / "preflight.json",
        {
            "planned_fixture": fixture,
            "source_started": False,
            "system": CONFIG["system"],
        },
    )
    # Freeze run metadata before input; later kind recreation/config changes
    # must not relabel this case with a newer environment or contract.
    for name in ["environment.json", "kubernetes-version.json"]:
        source = RESULTS / name
        if source.exists():
            save(path / name, json.loads(source.read_text()))
    contract = RESULTS.parent / "deploy/contract.json"
    if contract.exists():
        save(path / "contract.json", json.loads(contract.read_text()))
    source_proof(path)
    storage_snapshot(path / "storage-before")
    save(path / "fixture.json", fixture)
    save(
        path / "case.json",
        {
            "kind": kind,
            "system": CONFIG["system"],
            "cluster_generation": owned_node["Id"],
            "performance_level": 3,
            "scope": "Native logical projection; single-host Kubernetes recovery, not HA",
        },
    )
    relative = path.relative_to(RESULTS)
    common = [
        "--backend=" + CONFIG["system"],
        "--fixture=/results/" + str(relative / "fixture.json"),
        "--output=/results/" + str(relative / "data"),
    ]
    reader = None
    publisher = None
    passed = False
    from observe import Observer

    observer = Observer(path)
    observer.start()
    try:
        publisher = workload_job(
            "publish-" + path.name[:16],
            ["--mode=publish", *common],
            cpu="0.75",
            memory="384Mi",
        )
        if prior:
            reader = workload_job(
                "watch-" + path.name[:16],
                [
                    "--mode=watch",
                    *common,
                    "--prior-fixture=/results/"
                    + str(prior.relative_to(RESULTS) / "fixture.json"),
                ],
                cpu="0.25",
                memory="128Mi",
            )
        if kind == "failover":
            deadline = time.monotonic() + 90
            while not live_ready(path):
                if not actor_running(publisher) or (
                    reader and not actor_running(reader)
                ):
                    raise RuntimeError("Live workload stopped before fault")
                if time.monotonic() > deadline:
                    raise TimeoutError(
                        "No verified recent baseline; fault not injected"
                    )
                time.sleep(1)
            pod, old_status, cid = backend_pod()
            save(path / "pod-before-fault.json", pod)
            claims = claim_identities()
            save(path / "claims-before-fault.json", claims)
            started = time.monotonic()
            run(
                [
                    *DOCKER,
                    "exec",
                    owned_node["Name"].lstrip("/"),
                    "crictl",
                    "stop",
                    "--timeout",
                    "0",
                    cid,
                ]
            )
            stopped = json.loads(
                run(
                    [
                        *DOCKER,
                        "exec",
                        owned_node["Name"].lstrip("/"),
                        "crictl",
                        "inspect",
                        cid,
                    ]
                ).stdout
            )
            save(path / "stopped-native-container.json", stopped)
            if stopped["status"].get("exitCode") != 137:
                raise RuntimeError("Native SIGKILL exit 137 not established")
            deadline = time.monotonic() + 120
            while time.monotonic() < deadline:
                if not actor_running(publisher) or (
                    reader and not actor_running(reader)
                ):
                    raise RuntimeError("Live workload stopped during native recovery")
                try:
                    current, state, new_cid = backend_pod()
                    if current["metadata"]["uid"] != pod["metadata"]["uid"]:
                        raise RuntimeError(
                            "Unexpected Pod replacement; retained-container case changed"
                        )
                    if (
                        new_cid != cid
                        and state["restartCount"] > old_status["restartCount"]
                    ):
                        save(path / "pod-after-fault.json", current)
                        after_claims = claim_identities()
                        save(path / "claims-after-fault.json", after_claims)
                        if after_claims != claims:
                            raise RuntimeError(
                                "Persistent claim identity changed during retained recovery"
                            )
                        save(
                            path / "recovery.json",
                            {
                                "container_ready_s": time.monotonic() - started,
                                "old_container_id": cid,
                                "new_container_id": new_cid,
                                "same_pod_uid": True,
                                "scope": "Native readiness; full ACK audit follows",
                            },
                        )
                        break
                except (KeyError, StopIteration):
                    pass
                except RuntimeError as error:
                    if str(error) != "Native target is not ready before fault":
                        raise
                time.sleep(1)
            else:
                raise TimeoutError("Native container did not recover within 120 s")
        finish_job(publisher, path / "publisher.log")
        # Exporter-side batching is explicitly asynchronous. Keep old/recent
        # reads live through the declared drain observation before the full
        # frozen-history cut; this is not a query-visibility latency guarantee.
        time.sleep(CONFIG.get("post_publish_observation_s", 0))
        if reader:
            (path / "data/stop").touch()
            finish_job(reader, path / "reader.log", timeout=60)
        rows = [
            json.loads(line)
            for line in (path / "publisher.log").read_text().splitlines()
            if line.startswith("{")
        ]
        summaries = [row for row in rows if "planned_items" in row]
        if len(summaries) != 3 or any(
            not r["completed"] or r["emitted_items"] != r["planned_items"]
            for r in summaries
        ):
            raise RuntimeError("Publication incomplete; preserve original source")
        if kind != "failover" and any(r["unacknowledged_requests"] for r in summaries):
            raise RuntimeError("Healthy source admission failed")
        fence(path)
        audit(path)
        if prior:
            audit(prior)
        storage_snapshot(path / "storage-after")
        passed = True
    except BaseException:
        (path / "failure.txt").write_text(traceback.format_exc())
        # Ask the applications to stop; never reset their source or hide a
        # partial publication. Only clean exits permit freezing its ACK history.
        try:
            (path / "data").mkdir(exist_ok=True)
            (path / "data/stop").touch()
            for job in [publisher, reader]:
                if job is not None:
                    finish_job(
                        job,
                        path / (job["metadata"]["name"] + "-failure.log"),
                        timeout=65,
                    )
            if publisher is not None:
                fence(path)
                if not list((path / "readbacks").glob("*/readback.json")):
                    audit(path)
        except Exception:
            (path / "failure-audit-incomplete.txt").write_text(traceback.format_exc())
        raise
    finally:
        observer.finish()
        save(
            path / "status.json",
            {
                "common_projection_passed": passed and not observer.errors,
                "lossless_otlp_roundtrip": False,
                "measurement_errors": observer.errors,
            },
        )
    if observer.errors:
        raise RuntimeError("Resource measurement failed: " + "; ".join(observer.errors))
    print(path)


def control():
    existing = [p for p in cases() if case_metadata(p)["kind"] == "control"]
    if not existing:
        publish_case("control", 100)
    else:
        audit(existing[0])


def verify_all():
    owned_cases = cases()
    if not owned_cases:
        raise RuntimeError("No acknowledged control exists")
    for path in owned_cases:
        if not (path / "status.json").exists() or not json.loads(
            (path / "status.json").read_text()
        ).get("common_projection_passed"):
            raise RuntimeError(
                "Failed/incomplete original case blocks qualification or deletion: "
                + path.name
            )
        audit(path)


if __name__ == "__main__":
    action = sys.argv[1]
    if action == "test":
        verify_all()
    elif action == "reconcile":
        # New read-only cuts never replace the original case verdict.
        for path in cases():
            print(audit(path))
    elif action in ["full", "failover"]:
        publish_case(action, 10000)
    else:
        raise ValueError("Unknown example workload action")
